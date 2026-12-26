//! One disposable set of aligned stems per comparison. No live mixer edits.
use super::*;
use daw_mcp::tools::{MidiVoice, PartNote, RoleOverride};
use std::collections::{BTreeMap, BTreeSet};

const VOICES: [MidiVoice; 3] = [MidiVoice::Melody, MidiVoice::Bass, MidiVoice::Chords];
pub(super) const OUTDATED: &str =
    "A source role changed. Discard this combination and combine again.";
type Render = fn(McpBounce, &AtomicBool) -> Result<Value, String>;

struct Stem {
    raw: Arc<DecodedAudio>,
    matched: Arc<DecodedAudio>,
    mix: Value,
}
type Stems = BTreeMap<MidiVoice, Stem>;
pub(super) struct Parts {
    pub id: String,
    pub track: u64,
    notes: Vec<PartNote>,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Stems, String>>,
    result: Option<Result<Stems, String>>,
}

impl Drop for Parts {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Parts {
    pub(super) fn is_rendering(&self) -> bool {
        self.result.is_none()
    }

    pub fn poll(&mut self) {
        if self.result.is_none() {
            self.result = match self.rx.try_recv() {
                Ok(x) => Some(x),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Solo render stopped.".into())),
            };
        }
    }
    pub fn playing(&self, active: &std::sync::Weak<DecodedAudio>) -> Option<MidiVoice> {
        self.result
            .as_ref()?
            .as_ref()
            .ok()?
            .iter()
            .find_map(|(&role, s)| {
                (active.ptr_eq(&Arc::downgrade(&s.raw))
                    || active.ptr_eq(&Arc::downgrade(&s.matched)))
                .then_some(role)
            })
    }
    pub fn status(&self, active: &std::sync::Weak<DecodedAudio>) -> Value {
        let mut response =
            json!({"preview_id":self.id,"track":self.track,"playing":self.playing(active)});
        match &self.result {
            None => response["status"] = json!("rendering"),
            Some(Err(e)) => {
                response["status"] = json!("failed");
                response["reason"] = json!(e);
            }
            Some(Ok(stems)) => {
                response["status"] = json!("ready");
                response["voices"] = json!(stems.iter().map(|(role,s)|json!({
                    "voice":role,"note_count":self.notes.iter().filter(|n|n.role==*role).count(),
                    "frames":s.raw.frame_count(),"mix":s.mix
                })).collect::<Vec<_>>());
            }
        }
        response
    }
}

struct Job {
    project: Project,
    origin: Option<PathBuf>,
    range: [u64; 2],
    track: u64,
    gain: f64,
    frames: usize,
}
impl Job {
    fn render(
        mut self,
        notes: &[PartNote],
        cancel: &AtomicBool,
        cache: Option<Cache>,
        render: Render,
    ) -> Result<Stems, String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let run = cache::Run::new(cache);
        let cached_render = |job, cancel: &AtomicBool| run.bounce(job, cancel, &render);
        self.project.transport.loop_region = daw_core::LoopRegion {
            enabled: true,
            start_tick: self.range[0],
            end_tick: self.range[1],
        };
        for t in &mut self.project.tracks {
            t.solo = t.id == self.track;
            t.audio_clips.clear();
            if t.solo {
                t.muted = false;
            } else {
                t.clips.clear();
            }
        }
        let voice_jobs: Vec<_> = VOICES
            .into_iter()
            .filter_map(|role| {
                let ids: BTreeSet<_> = notes
                    .iter()
                    .filter(|n| n.role == role)
                    .map(|n| (n.clip_id, n.note_id))
                    .collect();
                (!ids.is_empty()).then_some((role, ids))
            })
            .collect();
        let results = ordered(&voice_jobs, |(role, ids)| {
            if cancel.load(Ordering::Relaxed) {
                return Err("Solo cancelled".into());
            }
            let mut project = self.project.clone();
            let track = project.track_mut(self.track).ok_or("Track unavailable")?;
            track.clips.retain_mut(|c| {
                c.notes.retain(|n| ids.contains(&(c.id, n.id)));
                !c.notes.is_empty()
            });
            let path = dir.path().join(format!("solo-{role:?}.wav"));
            let args = json!({"output_path":path,"range":"loop","format":"float32","sample_rate":RATE,"tail_secs":0.0,"analyze_tracks":false});
            let report = cached_render(
                McpBounce {
                    project,
                    origin: self.origin.clone(),
                    args: args.as_object().unwrap().clone(),
                },
                cancel,
            )?;
            if report["partial"] == true || report["latency_capped"] == true {
                return Err("Solo incomplete. Check media and plug-in latency.".into());
            }
            let raw = daw_engine::audio_file::decode_audio_file_limited(&path, MAX_FRAMES)
                .map_err(|e| e.to_string())?;
            if raw.frame_count() != self.frames || raw.sample_rate != RATE {
                return Err(
                    "Solo length differs from the mix. Prepare the comparison again.".into(),
                );
            }
            Ok((
                *role,
                Stem {
                    matched: attenuate(&raw, self.gain),
                    raw,
                    mix: report["mix"].clone(),
                },
            ))
        })?;
        Ok(results.into_iter().collect())
    }
}

impl DawApp {
    pub(super) fn review_parts(
        &mut self,
        ctx: &egui::Context,
        args: &Value,
        render: Render,
    ) -> Result<Value, String> {
        self.coproducer_mutation_guard()?;
        let id = args["preview_id"].as_str().ok_or("preview_id required")?;
        let track = args["track"].as_u64().ok_or("Choose a MIDI track")?;
        let a = self
            .coproducer
            .audition
            .as_ref()
            .ok_or("Prepare this preview first")?;
        let index = a.index(id).ok_or("Preview expired")?;
        let mix = &a
            .result
            .as_ref()
            .ok_or("Still rendering")?
            .as_ref()
            .map_err(Clone::clone)?
            .versions[index];
        let range = a.range;
        let state = &self.coproducer;
        let preview = state
            .preview
            .iter()
            .chain(state.memory.alternatives())
            .find(|p| p.id() == id)
            .ok_or("Preview expired")?;
        if preview.outdated_parts() {
            return Err(OUTDATED.into());
        }
        if !preview.supplies(track) {
            return Err("Choose a track with proposed MIDI changes.".into());
        }
        let mut notes = preview.part_notes(track, range)?;
        if notes.is_empty() {
            return Err("No complete MIDI notes in this range.".into());
        }
        let job = Job {
            project: preview.projects().1.clone(),
            origin: self.doc.path.clone(),
            range,
            track,
            gain: mix.gain_db,
            frames: mix.raw.frame_count(),
        };
        let correct = args["action"] == "correct";
        let edits: Vec<RoleOverride> = if correct {
            serde_json::from_value(args["role_overrides"].clone())
                .map_err(|e| format!("Invalid role overrides: {e}"))?
        } else {
            vec![]
        };
        let was_solo = a
            .parts
            .as_ref()
            .and_then(|p| p.playing(&self.audio.preview_voice))
            .is_some();
        let cache = state.render_cache.for_worker(render);
        let state = &mut self.coproducer;
        let active = state.preview.as_mut().ok_or("Preview expired")?;
        let next = if correct {
            let next = state
                .memory
                .correct_parts(active, id, track, range, &edits)?;
            // Refresh provenance and ambiguity flags from the committed map.
            let updated = state
                .memory
                .directions(active)
                .into_iter()
                .find(|p| p.id() == next)
                .ok_or("Preview expired")?;
            notes = updated.part_notes(track, range)?;
            next
        } else {
            id.to_owned()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        let render_notes = notes.clone();
        std::thread::Builder::new()
            .name("coproducer-parts".into())
            .spawn(move || {
                let _ = tx.send(job.render(&render_notes, &flag, cache, render));
                wake.request_repaint();
            })
            .map_err(|e| e.to_string())?;
        let a = state.audition.as_mut().unwrap();
        if correct
            && let Some(Ok(audio)) = a.result.as_mut()
            && let Some(v) = audio.versions.get_mut(index)
        {
            v.replaced_id = Some(id.to_owned());
        }
        a.ids[index - 1] = next.clone();
        // Dropping any prior in-flight Parts cancels its worker without tearing
        // down the parent comparison.
        a.parts = Some(Parts {
            id: next.clone(),
            track,
            notes,
            rx,
            cancel,
            result: None,
        });
        if was_solo {
            self.send_command(Command::PreviewAudio(None));
        }
        Ok(
            json!({"status":"rendering","preview_id":next,"track":track,"range":range,"corrected":edits.len()}),
        )
    }
}

impl Parts {
    pub fn buffer(&self, args: &Value, matched: bool) -> Result<Arc<DecodedAudio>, String> {
        if args["track"].as_u64() != Some(self.track) {
            return Err("Prepare this track first.".into());
        }
        let voice: MidiVoice = serde_json::from_value(args["voice"].clone())
            .map_err(|_| "Choose melody, bass or chords.")?;
        let stems = self
            .result
            .as_ref()
            .ok_or("Still rendering parts")?
            .as_ref()
            .map_err(Clone::clone)?;
        let s = stems.get(&voice).ok_or("No notes assigned to this part.")?;
        Ok(Arc::clone(if matched { &s.matched } else { &s.raw }))
    }
}

fn color(role: MidiVoice) -> egui::Color32 {
    match role {
        MidiVoice::Melody => theme::role::ACCENT,
        MidiVoice::Bass => theme::role::ONLINE,
        MidiVoice::Chords => theme::role::SOLO,
    }
}

#[derive(Default, Clone)]
struct Selection {
    indices: BTreeSet<usize>,
    stack: Vec<usize>,
}
impl Parts {
    pub fn panel(
        &self,
        ui: &mut egui::Ui,
        project: &Project,
        range: [u64; 2],
        playing: Option<MidiVoice>,
    ) -> Option<Value> {
        let mut action = None;
        let args = |name: &str| json!({"action":name,"track":self.track,"preview_id":self.id});
        let key = ui.scope_id().with(("parts", &self.id, self.track, range));
        let mut pick = ui
            .data(|d| d.get_temp::<Selection>(key))
            .unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            ui.strong(
                project
                    .track(self.track)
                    .map_or("Parts", |t| t.name.as_str()),
            );
            if ui.selectable_label(playing.is_none(), "Full mix").clicked() {
                action = Some(args("proposed"));
            }
            match &self.result {
                None => {
                    ui.spinner();
                    ui.small("Rendering solos…");
                }
                Some(Err(e)) => {
                    ui.colored_label(theme::role::DANGER, e);
                    if ui.button("Retry").clicked() {
                        action = Some(args("parts"));
                    }
                }
                Some(Ok(stems)) => {
                    for role in VOICES {
                        let label =
                            egui::RichText::new(format!("Solo {role:?}")).color(color(role));
                        if ui
                            .add_enabled(
                                stems.contains_key(&role),
                                egui::Button::selectable(playing == Some(role), label),
                            )
                            .clicked()
                        {
                            let mut a = args("solo");
                            a["voice"] = json!(role);
                            action = Some(a);
                        }
                    }
                }
            }
        });
        let lo = self.notes.iter().map(|n| n.pitch).min().unwrap_or(0);
        let hi = self.notes.iter().map(|n| n.pitch).max().unwrap_or(127);
        let height = ((f32::from(hi - lo) + 1.) * 8.).clamp(88., 180.);
        let (rect, res) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::click(),
        );
        res.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), "Part piano roll")
        });
        let paint = ui.painter_at(rect);
        paint.rect_filled(rect, 4., ui.visuals().extreme_bg_color);
        let x = |t: u64| {
            rect.left() + rect.width() * (t - range[0]) as f32 / (range[1] - range[0]) as f32
        };
        let row = height / (f32::from(hi - lo) + 1.);
        let meter = project.signature_map();
        for bar in meter.bar_index(range[0])..=meter.bar_index(range[1] - 1) {
            let left = x(meter.bar_tick(bar).max(range[0]));
            paint.vline(
                left,
                rect.y_range(),
                ui.visuals().widgets.noninteractive.bg_stroke,
            );
            paint.text(
                egui::pos2(left + 2., rect.top()),
                egui::Align2::LEFT_TOP,
                (bar + 1).to_string(),
                egui::FontId::monospace(10.5),
                ui.visuals().weak_text_color(),
            );
        }
        let mut hits = Vec::new();
        let mut markers = Vec::new();
        for (i, n) in self.notes.iter().enumerate() {
            let left = x(n.start_tick);
            let right = x(n.start_tick.saturating_add(n.duration_ticks).min(range[1]));
            let top = rect.top() + row * f32::from(hi - n.pitch);
            let r = egui::Rect::from_min_size(
                egui::pos2(left, top),
                egui::vec2((right - left - 1.).max(3.), (row - 1.).clamp(3., 12.)),
            );
            let selected = pick.indices.contains(&i);
            let tint = color(n.role);
            paint.rect_filled(
                r,
                1.,
                if selected {
                    theme::palette::HIGHLIGHT
                } else {
                    tint
                },
            );
            if n.ambiguous_unison {
                markers.push(r.left_center());
            }
            if res
                .hover_pos()
                .is_some_and(|pos| r.expand(1.).contains(pos))
            {
                hits.push(i);
            }
        }
        for pos in markers {
            paint.circle_filled(pos, 3., theme::role::DANGER);
        }
        if let Some(&i) = hits.last() {
            let n = self.notes[i];
            if res.clicked() {
                if !ui.input(|input| input.modifiers.shift) {
                    pick.indices.clear();
                }
                pick.stack = hits.clone();
                if hits.len() == 1 && !pick.indices.insert(i) {
                    pick.indices.remove(&i);
                }
            }
            res.on_hover_text(format!(
                "{} · {} · {:?} ({}) · {} overlapping",
                daw_mcp::music::format_pitch(n.pitch),
                meter.position(n.start_tick),
                n.role,
                n.source(),
                hits.len()
            ));
        }
        ui.small("Click a note · Shift-click to add · Red dots mark uncertain unisons");
        if pick.stack.len() > 1 {
            ui.small("Choose individual overlapping notes");
            egui::ScrollArea::vertical()
                .id_salt(key)
                .max_height(90.)
                .show(ui, |ui| {
                    for &i in &pick.stack {
                        let n = self.notes[i];
                        let mut selected = pick.indices.contains(&i);
                        if ui
                            .checkbox(
                                &mut selected,
                                format!(
                                    "#{} · {} · {:?} · {} · velocity {}",
                                    n.note_id,
                                    daw_mcp::music::format_pitch(n.pitch),
                                    n.role,
                                    n.source(),
                                    n.velocity
                                ),
                            )
                            .changed()
                        {
                            if selected {
                                pick.indices.insert(i);
                            } else {
                                pick.indices.remove(&i);
                            }
                        }
                    }
                });
        }
        if !pick.indices.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Assign {} to", pick.indices.len()));
                for role in VOICES {
                    if ui
                        .add_enabled(
                            pick.indices.len() <= 128 && self.result.is_some(),
                            egui::Button::new(format!("{role:?}")),
                        )
                        .clicked()
                    {
                        let mut a = args("correct");
                        a["role_overrides"] = json!(
                            pick.indices
                                .iter()
                                .map(|&i| RoleOverride {
                                    clip_id: self.notes[i].clip_id,
                                    note_id: self.notes[i].note_id,
                                    role
                                })
                                .collect::<Vec<_>>()
                        );
                        action = Some(a);
                    }
                }
                if ui.button("Clear selection").clicked() {
                    pick = Selection::default();
                }
            });
            if pick.indices.len() > 128 {
                ui.small("Select up to 128 notes at a time.");
            }
        }
        ui.data_mut(|d| d.insert_temp(key, pick));
        action
    }
}
