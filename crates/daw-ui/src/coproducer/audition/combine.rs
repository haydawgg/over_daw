//! The panel and MCP both stage a separate, exact direction from verified tracks.
use super::*;
use daw_mcp::tools::{BatchPreview, DirectionPart, MidiVoice, stage_combination};
use std::collections::BTreeMap;

impl DawApp {
    pub(in crate::coproducer) fn combine_directions(
        &mut self,
        ctx: &egui::Context,
        args: &Value,
    ) -> Result<Value, String> {
        self.combine_with(ctx, args, offline)
    }

    /// Start a combination from the desktop picker. Hash the reviewed source
    /// audio on a worker first, so the window keeps drawing, and stage the
    /// parts once that one check passes.
    pub(in crate::coproducer) fn request_combination(&mut self, ctx: &egui::Context, args: Value) {
        if self.coproducer.media_check.is_some() {
            return;
        }
        let checks = self.media_for_rpc(Some("combine_directions"), &args);
        if !checks.is_empty() {
            self.start_media_check(ctx, checks, super::media::Request::Combine(args));
            return;
        }
        if let Err(e) = self.combine_directions(ctx, &args) {
            self.coproducer.record_activity(&e);
            self.set_status(e, true, self.last_ui_time);
        }
    }

    pub(super) fn combine_with(
        &mut self,
        ctx: &egui::Context,
        args: &Value,
        render: fn(McpBounce, &AtomicBool) -> Result<Value, String>,
    ) -> Result<Value, String> {
        let parts: Vec<DirectionPart> = serde_json::from_value(args["parts"].clone())
            .map_err(|err| format!("Invalid track choices: {err}"))?;
        self.poll_audition();
        let a = self
            .coproducer
            .audition
            .as_ref()
            .filter(|a| a.compare_all)
            .ok_or("Compare all directions before combining parts.")?;
        let range = a.range;
        let matched = a.matched;
        let ui_time = self.last_ui_time;
        let mut result =
            stage_combination(&mut DawAppMcpAdapter { app: self, ui_time }, &parts, range)?;
        let id = result["preview_id"].clone();
        // Keep the new preview visible even if starting the worker fails. Apply
        // remains disabled until verification completes successfully.
        match self.audition_with(
            ctx,
            &json!({"action":"prepare","preview_id":id,"compare_all":true,"matched":matched}),
            render,
        ) {
            Ok(_) => result["status"] = json!("rendering"),
            Err(e) => {
                result["status"] = json!("failed");
                result["reason"] = json!(e);
                self.set_status(e, true, ui_time);
            }
        }
        Ok(result)
    }
}

#[derive(Clone)]
struct Choice {
    split: bool,
    manual: bool,
    automatic: Option<Vec<Option<[usize; 3]>>>,
    pitch: u8,
    // Whole track, melody, bass, chords. Zero means original.
    picks: [usize; 4],
}
impl Default for Choice {
    fn default() -> Self {
        Self {
            split: false,
            manual: false,
            automatic: None,
            pitch: 60,
            picks: [0; 4],
        }
    }
}

pub(super) fn picker(
    ui: &mut egui::Ui,
    project: &Project,
    directions: &[&BatchPreview],
    audio: &Comparison,
    range: [u64; 2],
    enabled: bool,
) -> Option<Vec<DirectionPart>> {
    if directions.len() >= 4 {
        ui.weak("Discard a direction to make room for a new combination.");
        return None;
    }
    let mut submit = None;
    let key = ui.scope_id().with((
        "combine",
        range,
        directions.iter().map(|p| p.id()).collect::<Vec<_>>(),
    ));
    egui::CollapsingHeader::new("Combine directions")
        .id_salt(key)
        .show(ui, |ui| {
            ui.small("Choose a whole track or separate melody, bass and chords automatically. Unselected parts stay original.");
            let mut picks = ui.data(|d| d.get_temp::<BTreeMap<u64,Choice>>(key)).unwrap_or_default();
            let available: Vec<_> = directions.iter().map(|p| p.part_tracks()).collect();
            let mut parts=Vec::new();
            let mut invalid=false;
            for t in &project.tracks {
                if !available.iter().any(|tracks| tracks.contains(&t.id)) {
                    continue;
                }
                let choice=picks.entry(t.id).or_default();
                let counts=|pitch| directions.iter().map(|p|p.voice_counts(t.id,range,pitch)).collect::<Vec<_>>();
                let can_split=directions.iter().any(|p|p.voice_counts(t.id,range,Some(choice.pitch)).is_some());
                ui.push_id(t.id,|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&t.name).on_hover_text(format!("Track {}",t.id));
                        if can_split {
                            ui.checkbox(&mut choice.split,"Split MIDI");
                        }
                        if choice.split {
                            ui.selectable_value(&mut choice.manual,false,"Auto").on_hover_text("Use remembered roles first. Infer unlabeled notes from phrasing and pitch movement. Hover over a source to see the breakdown.");
                            ui.selectable_value(&mut choice.manual,true,"By pitch");
                        }
                        if choice.split && choice.manual {
                            ui.label("Melody starts at");
                            ui.add(egui::DragValue::new(&mut choice.pitch).range(1..=127));
                            ui.strong(daw_mcp::music::format_pitch(choice.pitch));
                        }
                    });
                    let registers=if !choice.split {
                        Vec::new()
                    } else if choice.manual {
                        counts(Some(choice.pitch))
                    } else {
                        choice.automatic.get_or_insert_with(||counts(None)).clone()
                    };
                    let rows:&[(usize,&str,Option<MidiVoice>)]=if choice.split && !choice.manual {
                        &[(1,"Melody",Some(MidiVoice::Melody)),(2,"Bass",Some(MidiVoice::Bass)),(3,"Chords",Some(MidiVoice::Chords))]
                    } else if choice.split {
                        &[(1,"Melody ≥",Some(MidiVoice::Melody)),(2,"Bass <",Some(MidiVoice::Bass))]
                    }else{
                        &[(0,"",None)]
                    };
                    for &(row,name,voice) in rows {
                        let pick=&mut choice.picks[row];
                        ui.horizontal_wrapped(|ui| {
                            if voice.is_some() && !choice.manual {
                                ui.label(name);
                            } else if voice.is_some() {
                                let pitch=daw_mcp::music::format_pitch(choice.pitch);
                                ui.label(format!("{name} {pitch}"));
                            }
                            ui.selectable_value(pick,0,"Original");
                            for (i,p) in directions.iter().enumerate() {
                                let count=voice.map(|v| {
                                    let lane=v as usize;
                                    registers[i].unwrap_or_default()[lane]
                                });
                                let selectable=audio.versions[i+1].blocked.is_none()
                                    && available[i].contains(&t.id) && count!=Some(0);
                                let label=match count {
                                    Some(n)=>format!("{} · {n} notes",p.direction()),
                                    None=>p.direction().to_string(),
                                };
                                let button=egui::Button::selectable(*pick==i+1,label);
                                if ui.add_enabled(selectable,button).on_hover_ui(|ui| {
                                    ui.label(p.label());
                                    if let (Some(v),Some(n))=(voice,count) && !choice.manual {
                                        let [writer,user]=p.remembered_counts(t.id,range,v);
                                        ui.label(format!("{writer} written · {user} manual · {} inferred",n.saturating_sub(writer+user)));
                                    }
                                }).clicked() {
                                    *pick=i+1;
                                }
                                if *pick==i+1 && !selectable {
                                    invalid=true;
                                }
                            }
                        });
                        if *pick!=0 {
                            parts.push(DirectionPart {
                                role_overrides:Vec::new(),
                                track:t.id,
                                preview_id:directions[*pick-1].id().to_owned(),
                                voice,
                                split_pitch:(voice.is_some() && choice.manual).then_some(choice.pitch)
                            });
                        }
                    }
                });
            }
            if invalid {
                ui.colored_label(theme::role::SOLO,"A selected part is unavailable. Adjust the split or change the source.");
            }
            let different=parts.iter().map(|p|&p.preview_id)
                .collect::<std::collections::BTreeSet<_>>().len();
            let checking = ui
                .ctx()
                .data(|d| d.get_temp::<bool>(egui::Id::unique("coproducer_media_checking")))
                .unwrap_or(false);
            let button = theme::Button::primary(if checking {
                "Checking audio…"
            } else {
                "Preview combination"
            });
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(enabled && !invalid && different >= 2 && !checking, button)
                    .on_disabled_hover_text(if checking {
                        "Verifying source audio files before combining."
                    } else {
                        "Choose parts from at least two directions."
                    })
                    .clicked()
                {
                    submit = Some(parts);
                }
                if checking {
                    ui.spinner();
                }
            });
            ui.data_mut(|d| d.insert_temp(key, picks));
        });
    submit
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_mcp::tools::call_tool_with_discovery;
    fn render(job: McpBounce, _: &AtomicBool) -> Result<Value, String> {
        daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
    }
    fn call(app: &mut DawApp, name: &str, args: Value) -> Result<Value, String> {
        call_tool_with_discovery(&mut DawAppMcpAdapter { app, ui_time: 1. }, name, &args)
    }
    fn ready(app: &mut DawApp, ctx: &egui::Context, id: &Value) -> Value {
        // Only a guard against a hung render, not a speed test: on a loaded
        // Windows CI runner a full comparison can take well over 30 seconds.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            let status = app
                .audition(ctx, &json!({"action":"status","preview_id":id}))
                .unwrap();
            if status["status"] != "rendering" {
                assert_eq!(status["status"], "ready", "{status}");
                return status;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    // Drive actual egui hit testing: clicking a stack must not silently
    // select the last-painted note along with the requested copy.
    fn correct_stack_in_panel(app: &DawApp, note: &Value) -> Value {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let a = app.coproducer.audition.as_ref().unwrap();
        let panel = a.parts.as_ref().unwrap();
        let mut tick = 0;
        let mut frame = |events| {
            tick += 1;
            let mut request = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(460., 640.),
                    )),
                    time: Some(tick as f64 / 60.),
                    events,
                    ..Default::default()
                },
                |ui| {
                    request = panel.panel(ui, &app.project, a.range, None);
                },
            );
            output.textures_delta.clear();
            let nodes = output.platform_output.accesskit_update.unwrap().nodes;
            let bounds = nodes
                .iter()
                .filter_map(|(_, n)| {
                    let label = n.label().or_else(|| n.value())?.to_owned();
                    let r = n.bounds()?;
                    Some((
                        label,
                        egui::Rect::from_min_max(
                            egui::pos2(r.x0 as f32, r.y0 as f32),
                            egui::pos2(r.x1 as f32, r.y1 as f32),
                        ),
                    ))
                })
                .collect::<Vec<_>>();
            (request, bounds)
        };
        let find = |nodes: &[(String, egui::Rect)], name: &str| {
            nodes
                .iter()
                .find(|(text, _)| text.starts_with(name))
                .unwrap_or_else(|| panic!("Missing {name} in {nodes:?}"))
                .1
        };
        frame(vec![]);
        let (_, nodes) = frame(vec![]);
        let roll = find(&nodes, "Part piano roll");
        let mut click = |pos| {
            let event = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(pos)]);
            frame(vec![event(true)]);
            frame(vec![event(false)])
        };
        let (_, nodes) = click(egui::pos2(
            roll.left() + roll.width() * 0.3,
            roll.top() + roll.height() * 12.5 / 30.,
        ));
        let (_, nodes) = click(find(&nodes, &format!("#{} ", note["note_id"])).center());
        click(find(&nodes, "Chords").center()).0.unwrap()
    }

    #[test]
    fn the_desktop_combine_checks_source_audio_off_the_ui_thread_once() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("loop.wav");
        let mut w = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 2,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..48000 {
            let v = (8000. * (i as f32 * 0.03).sin()) as i16;
            w.write_sample(v).unwrap();
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let audio = app.project.tracks[0].id;
        app.project
            .add_audio_clip(audio, "Loop", wav.display().to_string(), 0, 3840)
            .unwrap();
        let track = app.project.add_track("Piano").unwrap();
        let clip = app.project.add_clip(track, "Stack", 0, 3840).unwrap();
        let ctx = egui::Context::default();
        let mut ids = Vec::new();
        for (lead, bass) in [(72, 43), (76, 48)] {
            let r = call(
                &mut app,
                "batch",
                json!({"dry_run":true,"keep_previous":true,
                "actions":[{"tool":"write_midi_notes","args":{"track":track,"clip_id":clip,"notes":[
                    {"pitch":lead,"start":0,"role":"melody"},{"pitch":bass,"start":0,"role":"bass"}]}}]}),
            )
            .unwrap();
            ids.push(r["preview_id"].clone());
        }
        app.audition_with(
            &ctx,
            &json!({"action":"prepare","compare_all":true,"bars":1,"preview_id":ids[0]}),
            render,
        )
        .unwrap();
        ready(&mut app, &ctx, &ids[0]);
        app.poll_audition();
        assert!(
            app.coproducer
                .reviewed_media
                .contains_key(ids[0].as_str().unwrap()),
            "the comparison must hold a receipt for the audio file"
        );
        let staged = |app: &DawApp| app.coproducer.audition.as_ref().unwrap().ids.clone();
        let compared = staged(&app);
        app.request_combination(
            &ctx,
            json!({"parts":[
                {"track":track,"preview_id":ids[0],"voice":"melody"},
                {"track":track,"preview_id":ids[1],"voice":"bass"}
            ]}),
        );
        // Nothing was hashed or staged on this thread yet.
        assert!(app.coproducer.media_check.is_some());
        assert_eq!(staged(&app), compared);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        while app.poll_media_check(&ctx, 1.) && app.coproducer.media_check.is_some() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(app.coproducer.media_check.is_none());
        assert!(app.coproducer.checked_media.is_none());
        assert_ne!(staged(&app), compared, "the combination was staged");
    }

    #[test]
    fn solo_correct_and_retire_a_dependent_combination() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let track = app.project.add_track("Piano").unwrap();
        let clip = app.project.add_clip(track, "Stack", 0, 3840).unwrap();
        let _engine = crate::edit::tests::attach_engine(&mut app);
        let before = app.project.clone();
        let ctx = egui::Context::default();
        let mut ids = Vec::new();
        for (lead, bass) in [(72, 43), (76, 48)] {
            let r = call(
                &mut app,
                "batch",
                json!({"dry_run":true,"keep_previous":true,
                "actions":[{"tool":"write_midi_notes","args":{"track":track,"clip_id":clip,"notes":[
                    {"pitch":lead,"start":0,"role":"melody"},{"pitch":bass,"start":0,"role":"bass"},
                    {"pitch":60,"start":1,"role":"melody"},{"pitch":60,"start":1,"role":"bass"},
                    {"pitch":60,"start":1,"role":"chords"}]}}]}),
            )
            .unwrap();
            ids.push(r["preview_id"].clone());
        }
        app.audition_with(&ctx,&json!({"action":"prepare","compare_all":true,"start":"1.1.1","bars":1,"preview_id":ids[0]}),render).unwrap();
        ready(&mut app, &ctx, &ids[0]);
        let d = app
            .combine_with(
                &ctx,
                &json!({"parts":[
            {"preview_id":ids[0],"voice":"melody","track":track},
            {"preview_id":ids[1],"voice":"bass","track":track}]}),
                render,
            )
            .unwrap();
        ready(&mut app, &ctx, &d["preview_id"]);
        let parts = |app: &mut DawApp, id: &Value| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
            loop {
                let status = ready(app, &ctx, id);
                let part = &status["parts"];
                if part["status"] != "rendering" {
                    assert_eq!(part["status"], "ready", "{part}");
                    return part.clone();
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let request = json!({"action":"parts","track":track,"preview_id":ids[0]});
        app.audition_with(&ctx, &request, render).unwrap();
        assert_eq!(parts(&mut app, &ids[0])["voices"][0]["note_count"], 2);
        let solo = json!({"action":"solo","track":track,"voice":"melody","preview_id":ids[0]});
        assert_eq!(app.audition(&ctx, &solo).unwrap()["aligned_switch"], false);
        let mix = json!({"action":"proposed","preview_id":ids[0]});
        assert_eq!(app.audition(&ctx, &mix).unwrap()["aligned_switch"], true);
        let stop = json!({"action":"stop_playback","preview_id":ids[0]});
        daw_mcp::validate::validate_tool_args("audition_preview", stop.as_object().unwrap())
            .unwrap();
        assert_eq!(
            app.audition(&ctx, &stop).unwrap()["comparison_retained"],
            true
        );
        assert!(app.playing_direction().is_none());
        let again = app
            .audition(&ctx, &json!({"action":"status","preview_id":ids[0]}))
            .unwrap();
        assert_eq!(again["status"], "ready");
        assert_eq!(again["parts"]["status"], "ready");
        assert_eq!(app.audition(&ctx, &mix).unwrap()["aligned_switch"], false);
        let inspect = |app: &mut DawApp, id: &Value| {
            call(
                app,
                "get_preview_status",
                json!({"preview_id":id,"role_track":track}),
            )
            .unwrap()["roles"]["notes"]
                .clone()
        };
        let mut notes = inspect(&mut app, &ids[0]);
        let index = notes
            .as_array()
            .unwrap()
            .iter()
            .position(|n| n["pitch"] == 60 && n["role"] == "melody")
            .unwrap();
        let mut change = json!({"preview_id":ids[0],"action":"correct","track":track,"role_overrides":[{"clip_id":clip,"note_id":0,"role":"chords"}]});
        assert!(app.audition_with(&ctx, &change, render).is_err());
        change["role_overrides"][0]["note_id"] = notes[index]["note_id"].clone();
        assert_eq!(correct_stack_in_panel(&app, &notes[index]), change);
        for args in [&request, &solo, &change] {
            daw_mcp::validate::validate_tool_args("audition_preview", args.as_object().unwrap())
                .unwrap();
        }
        let correction = app.audition_with(&ctx, &change, render).unwrap();
        let new = &correction["preview_id"];
        assert_ne!(new, &ids[0]);
        assert!(app.audition(&ctx, &solo).is_err());
        let stems = parts(&mut app, new);
        assert_eq!(stems["voices"][0]["note_count"], 1);
        assert_eq!(stems["voices"][2]["note_count"], 2);
        notes[index]["role"] = json!("chords");
        notes[index]["source"] = json!("user");
        assert_eq!(inspect(&mut app, new), notes);
        for expired in [&ids[0], &d["preview_id"]] {
            assert!(call(&mut app, "apply_preview", json!({"preview_id":expired})).is_err());
        }
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
    }
    #[test]
    fn role_memory_survives_repair_and_combination_with_manual_correction() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let ctx = egui::Context::default();
        let track = app.project.add_track("Piano").unwrap();
        let clip = app.project.add_clip(track, "Song", 0, 11520).unwrap();
        let before = app.project.clone();
        let write = |notes: Value| json!({"tool":"write_midi_notes","args":{"track":track,"clip_id":clip,"notes":notes}});
        let inspect = |app: &mut DawApp, id: &Value| {
            call(
                app,
                "get_preview_status",
                json!({"preview_id":id,"role_track":track,"role_range":[3840,7680]}),
            )
            .unwrap()["roles"]["notes"]
                .clone()
        };
        // Deliberately use a low melody, two indistinguishable notes and
        // a verse edit. Repair drops the verse and reallocates all hook IDs.
        let a = call(
            &mut app,
            "batch",
            json!({"dry_run":true,"actions":[write(json!([
                {"pitch":70,"start":"1.1.1","role":"chords"},
                {"pitch":60,"start":"2.2.1","role":"bass"},
                {"pitch":60,"start":"2.2.1","role":"melody"},
                {"pitch":48,"start":"2.1.1","role":"melody"}
            ]))]}),
        )
        .unwrap();
        assert_eq!(a["remembered_notes"], 4);
        let original = inspect(&mut app, &a["preview_id"]);
        let b = call(
            &mut app,
            "batch",
            json!({"dry_run":true,"keep_previous":true,"actions":[write(json!([
                {"pitches":[57,64],"start":"2.1.1","role":"chords"},
                {"pitch":76,"start":"2.2.1","role":"melody"},
                {"pitch":40,"start":"2.3.1"}
            ]))]}),
        )
        .unwrap();
        assert_eq!(b["remembered_notes"], 3);
        let b_notes = inspect(&mut app, &b["preview_id"]);
        assert_eq!(b_notes[3]["source"], "auto");
        assert_eq!(b_notes[0]["role"], "chords");
        assert_eq!(b_notes[1]["role"], "chords");
        app.audition_with(&ctx,&json!({"action":"prepare","compare_all":true,"preview_id":b["preview_id"],"start":"2.1.1","bars":1}),render).unwrap();
        let status = ready(&mut app, &ctx, &b["preview_id"]);
        let fixed = &status["comparison"]["directions"][0]["preview_id"];
        assert_ne!(fixed, &a["preview_id"]);
        let notes = inspect(&mut app, fixed);
        assert_ne!(notes[0]["note_id"], original[0]["note_id"]);
        assert_eq!(notes[0]["role"], "melody");
        assert_eq!(notes[1]["role"], "bass");
        assert_eq!(notes[2]["role"], "melody");
        let parts = json!({"parts":[
            {"track":track,"preview_id":fixed,"voice":"melody"},
            {"track":track,"preview_id":b["preview_id"],"voice":"bass","role_overrides":[
                {"clip_id":clip,"note_id":b_notes[2]["note_id"],"role":"bass"}
            ]},
            {"track":track,"preview_id":b["preview_id"],"voice":"chords"}
        ]});
        daw_mcp::validate::validate_tool_args("combine_directions", parts.as_object().unwrap())
            .unwrap();
        let d = app.combine_with(&ctx, &parts, render).unwrap();
        assert_eq!(d["combined_from"][0]["role_sources"]["writer"], 2);
        assert_eq!(d["combined_from"][1]["role_sources"]["user"], 1);
        let combined = inspect(&mut app, &d["preview_id"]);
        let corrected = combined
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["pitch"] == 76)
            .unwrap();
        assert_eq!(corrected["role"], "bass");
        assert_eq!(corrected["source"], "user");
        assert_eq!(inspect(&mut app, &b["preview_id"]), b_notes);
        ready(&mut app, &ctx, &d["preview_id"]);
        assert_eq!(app.project, before);
    }

    #[test]
    fn invalid_roles_are_atomic_and_replaced_notes_forget_roles() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let track = app.project.add_track("Keys").unwrap();
        let clip = app.project.add_clip(track, "Phrase", 0, 3840).unwrap();
        let before = app.project.clone();
        let write = |note: Value| json!({"tool":"write_midi_notes","args":{"track":track,"clip_id":clip,"mode":"replace","notes":[note]}});
        let invalid = write(json!({"pitch":64,"start":0,"role":"unknown"}));
        assert!(
            call(
                &mut app,
                "batch",
                json!({"dry_run":true,"actions":[invalid]})
            )
            .is_err()
        );
        let r = call(
            &mut app,
            "batch",
            json!({"dry_run":true,"actions":[
                write(json!({"pitch":64,"start":0,"role":"bass"})),
                write(json!({"pitch":64,"start":0}))
            ]}),
        )
        .unwrap();
        assert_eq!(r["remembered_notes"], 0);
        assert_eq!(app.project, before);
    }

    #[test]
    fn same_track_voices_use_the_selected_pitch_split_and_reject_conflicts() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let ctx = egui::Context::default();
        let track = app.project.add_track("Piano").unwrap();
        let clip = app
            .project
            .add_clip(track, "Two hands", 3840, 3840)
            .unwrap();
        app.project.add_note(track, clip, 48, 60, 0, 240).unwrap();
        app.project.add_note(track, clip, 72, 85, 480, 240).unwrap();
        let before = app.project.clone();
        let mut ids = vec![];
        for (low, high) in [(40, 55), (54, 63)] {
            let r=call(&mut app,"batch",json!({"dry_run":true,"keep_previous":!ids.is_empty(),
                "actions":[{"tool":"write_midi_notes","args":{"track":track,"clip_id":clip,"mode":"replace",
                "notes":[{"pitch":low,"velocity":74,"start":"1.1.1","duration":"1/8"},
                         {"pitch":high,"velocity":91,"start":"1.2.1","duration":"1/4"}]}}]})).unwrap();
            ids.push(r["preview_id"].clone());
        }
        app.audition_with(&ctx,&json!({"action":"prepare","compare_all":true,"start":"2.1.1","bars":1,"preview_id":ids[0]}),render).unwrap();
        ready(&mut app, &ctx, &ids[0]);
        let args = json!({"parts":[
            {"track":track,"preview_id":ids[0],"voice":"melody","split_pitch":55},
            {"track":track,"preview_id":ids[1],"voice":"bass","split_pitch":55}
        ]});
        daw_mcp::validate::validate_tool_args("combine_directions", args.as_object().unwrap())
            .unwrap();
        for bad in [
            json!({"voice":"bass","split_pitch":56}),
            json!({"voice":"melody","split_pitch":55}),
            json!({}),
        ] {
            let mut invalid = args.clone();
            invalid["parts"][1] = bad;
            invalid["parts"][1]["track"] = json!(track);
            invalid["parts"][1]["preview_id"] = ids[1].clone();
            assert!(app.combine_with(&ctx, &invalid, render).is_err());
        }
        let mut empty = args.clone();
        for part in empty["parts"].as_array_mut().unwrap() {
            part["split_pitch"] = json!(80);
        }
        assert!(app.combine_with(&ctx, &empty, render).is_err());
        let reply = app.combine_with(&ctx, &args, render).unwrap();
        assert_eq!(reply["direction"], "C");
        assert_eq!(reply["combined_from"][0]["note_count"], 1);
        let id = &reply["preview_id"];
        let status = ready(&mut app, &ctx, id);
        assert!(
            status["comparison"]["directions"][2]["apply_blocker"].is_null(),
            "{status}"
        );
        assert_eq!(app.project, before);
        call(&mut app, "apply_preview", json!({"preview_id":id})).unwrap();
        let notes = &app.project.clip(track, clip).unwrap().notes;
        assert_eq!(notes.len(), 2);
        assert_ne!(notes[0].id, notes[1].id);
        assert_eq!(
            (
                notes[0].pitch,
                notes[0].velocity,
                notes[0].start_tick,
                notes[0].duration_ticks
            ),
            (54, 74, 0, 480)
        );
        assert_eq!(
            (
                notes[1].pitch,
                notes[1].velocity,
                notes[1].start_tick,
                notes[1].duration_ticks
            ),
            (55, 91, 960, 960)
        );
        assert!(app.perform_undo(2.));
        assert_eq!(app.project, before);
    }

    #[test]
    fn combined_preview_has_exact_tracks_fresh_ids_protected_bars_and_one_undo() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let ctx = egui::Context::default();
        let tracks =
            ["Lead", "Bass", "Kit", "Pad"].map(|name| app.project.add_track(name).unwrap());
        let before = app.project.clone();
        let mut ids = Vec::new();
        for i in 0..3 {
            // All proposals allocate the same local clip and note IDs in a different track order.
            let actions: Vec<_> = (0..4)
                .map(|j| {
                    json!({"tool":"write_midi_notes","args":{
                "track":tracks[(i+j)%4],"clip_start":"2.1.1","clip_length":"1 bar",
                "notes":[{"pitch":60+i*4+j,"start":"1.1.1","duration":"1/4","velocity":75}]}})
                })
                .collect();
            let reply = call(
                &mut app,
                "batch",
                json!({"dry_run":true,"keep_previous":i>0,"actions":actions,
                "intent":[{"track":tracks[i],"goal":"melody"}]}),
            )
            .unwrap();
            ids.push(reply["preview_id"].clone());
        }
        let parts: Vec<_> = (0..3)
            .map(|i| json!({"track":tracks[i],"preview_id":ids[i]}))
            .collect();
        let args = json!({"parts":parts});
        daw_mcp::validate::validate_tool_args("combine_directions", args.as_object().unwrap())
            .unwrap();
        assert!(app.combine_with(&ctx, &args, render).is_err());
        app.audition_with(&ctx,&json!({"action":"prepare","compare_all":true,"start":"2.1.1","bars":1,"preview_id":ids[0]}),render).unwrap();
        ready(&mut app, &ctx, &ids[0]);
        let mut bad = args.clone();
        bad["parts"][1]["track"] = json!(tracks[0]);
        assert!(app.combine_with(&ctx, &bad, render).is_err());
        bad["parts"][1]["preview_id"] = json!("stale");
        assert!(app.combine_with(&ctx, &bad, render).is_err());
        let d = app.combine_with(&ctx, &args, render).unwrap();
        assert_eq!(d["direction"], "D");
        assert_eq!(d["intent"].as_array().unwrap().len(), 3);
        let id = &d["preview_id"];
        assert!(call(&mut app, "apply_preview", json!({"preview_id":id})).is_err());
        let status = ready(&mut app, &ctx, id);
        assert_eq!(status["range"], json!([3840, 7680]));
        assert_eq!(
            status["comparison"]["directions"][3]["apply_blocker"],
            Value::Null,
            "{status}"
        );
        assert_eq!(
            &status["preview_ids"].as_array().unwrap()[..3],
            ids.as_slice()
        );
        assert!(app.combine_with(&ctx, &args, render).is_err());
        assert!(
            app.audition_with(
                &ctx,
                &json!({"action":"prepare","start":"1.1.1","bars":2,"preview_id":id}),
                render
            )
            .is_err()
        );
        assert_eq!(app.project, before);
        call(&mut app, "apply_preview", json!({"preview_id":id})).unwrap();
        let mut allocated = std::collections::BTreeSet::new();
        for (i, t) in tracks[..3].iter().enumerate() {
            let clip = &app.project.track(*t).unwrap().clips[0];
            assert!(allocated.insert(clip.id) && allocated.insert(clip.notes[0].id));
            assert_eq!(clip.notes[0].pitch, 60 + 4 * i as u8);
        }
        assert!(app.project.track(tracks[3]).unwrap().clips.is_empty());
        assert!(app.perform_undo(2.));
        assert_eq!(app.project, before);
    }
    #[test]
    fn refine_locks_roles_and_audio_until_a_new_combination_is_verified() {
        let mut app = DawApp::new();
        app.coproducer.read_only = false;
        let track = app.project.add_track("Keys").unwrap();
        let clip = app.project.add_clip(track, "Stack", 0, 11520).unwrap();
        let before = app.project.clone();
        let ctx = egui::Context::default();
        let mut ids = Vec::new();
        for (lead, bass) in [(72, 43), (76, 48)] {
            let r = call(&mut app, "batch", json!({
                "dry_run":true,"keep_previous":true,
                "actions":[{"tool":"write_midi_notes","args":{"track":track,"clip_id":clip,"notes":[
                    {"pitch":lead,"start":0,"role":"melody"},
                    {"pitch":bass,"start":3.5,"duration":"1/4","role":"bass"},
                    {"pitch":bass,"start":4,"role":"bass"},
                    {"pitch":60,"start":5,"role":"bass"},
                    {"pitch":60,"start":5,"role":"melody"},
                    {"pitch":bass,"start":6,"role":"bass"}]}}]
            })).unwrap();
            ids.push(r["preview_id"].clone());
        }
        let prepare = json!({"action":"prepare","compare_all":true,"start":"1.1.1","bars":2,"preview_id":ids[0]});
        app.audition_with(&ctx, &prepare, render).unwrap();
        ready(&mut app, &ctx, &ids[0]);
        let combo = json!({"parts":[
            {"preview_id":ids[0],"voice":"melody","track":track},
            {"preview_id":ids[1],"voice":"bass","track":track}]});
        let old = app.combine_with(&ctx, &combo, render).unwrap()["preview_id"].clone();
        ready(&mut app, &ctx, &old);
        let request = json!({"action":"refine","preview_id":old,"track":track,"voice":"bass",
            "method":"sparser","start":"2.1.1","bars":1});
        let mut replace = request.clone();
        replace["method"] = json!("replace");
        replace["notes"] = json!([{"clip_id":clip,"pitch":38,"velocity":90,"start_tick":3839,"duration_ticks":240}]);
        for args in [&request, &replace] {
            daw_mcp::validate::validate_tool_args("audition_preview", args.as_object().unwrap())
                .unwrap();
        }
        assert!(
            app.audition_with(&ctx, &replace, render)
                .unwrap_err()
                .contains("inside")
        );
        let notes = |app: &mut DawApp, id: &Value| {
            call(
                app,
                "get_preview_status",
                json!({"preview_id":id,"role_track":track}),
            )
            .unwrap()["roles"]["notes"]
                .as_array()
                .unwrap()
                .clone()
        };
        let original = notes(&mut app, &old);

        // An unstable render inside the chorus but outside the edit must
        // fail the second audio check without retiring the playable parent.
        fn drift(mut job: McpBounce, cancel: &AtomicBool) -> Result<Value, String> {
            if std::path::Path::new(job.args["output_path"].as_str().unwrap())
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("locked-parent-") && name.ends_with(".wav"))
            {
                let first = job
                    .project
                    .tracks
                    .iter_mut()
                    .flat_map(|t| &mut t.clips)
                    .flat_map(|c| &mut c.notes)
                    .min_by_key(|n| n.start_tick)
                    .unwrap();
                first.pitch += 1;
            }
            render(job, cancel)
        }
        app.audition_with(&ctx, &request, drift).unwrap();
        assert!(app.check_direction(old.as_str().unwrap()).is_err());
        let failed = ready(&mut app, &ctx, &old);
        assert_eq!(failed["refinement"]["status"], "failed", "{failed}");
        assert!(
            failed["refinement"]["reason"]
                .as_str()
                .unwrap()
                .contains("before")
        );
        app.check_direction(old.as_str().unwrap()).unwrap();
        assert_eq!(notes(&mut app, &old), original);

        let pending = app.audition_with(&ctx, &request, render).unwrap();
        assert_eq!(pending["previous_notes"], 3);
        assert_eq!(pending["locked_notes"], 3);
        let status = ready(&mut app, &ctx, &old);
        assert_eq!(status["refinement"]["status"], "ready", "{status}");
        let new = &status["refinement"]["preview_id"];
        assert_ne!(new, &old);
        assert_eq!(
            &status["preview_ids"].as_array().unwrap()[..2],
            ids.as_slice()
        );
        let revised = notes(&mut app, new);
        let mut expected = original;
        expected.retain(|n| n["role"] != "bass" || n["pitch"] != 60);
        for n in &mut expected {
            if n["pitch"] == 60 {
                n["ambiguous_unison"] = json!(false);
            }
        }
        assert_eq!(revised, expected);
        assert!(call(&mut app, "apply_preview", json!({"preview_id":old})).is_err());
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        // Compare All starts a fresh verification job. A mismatch before
        // the refined bar (but inside the original two bars) still blocks
        // Apply; a later genuinely clean render can approve the same ID.
        let repeat = json!({"action":"prepare","compare_all":true,"start":"1.1.1","bars":2,"preview_id":new});
        app.audition_with(&ctx, &repeat, drift).unwrap();
        ready(&mut app, &ctx, new);
        let error = app.check_direction(new.as_str().unwrap()).unwrap_err();
        assert!(error.contains("Locked bars changed"), "{error}");
        assert!(call(&mut app, "apply_preview", json!({"preview_id":new})).is_err());
        assert_eq!(app.project, before);
        assert_eq!(app.edits.undo_len(), 0);
        app.audition_with(&ctx, &repeat, render).unwrap();
        ready(&mut app, &ctx, new);
        app.check_direction(new.as_str().unwrap()).unwrap();
        call(&mut app, "apply_preview", json!({"preview_id":new})).unwrap();
        assert_eq!(app.project.clip(track, clip).unwrap().notes.len(), 5);
        assert!(app.perform_undo(2.));
        assert_eq!(app.project, before);
    }
}
