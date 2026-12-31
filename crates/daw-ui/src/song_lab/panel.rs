use super::*;
use crate::theme;
use egui::{ComboBox, RichText, Ui};

fn title(ui: &mut Ui, label: &str, hint: &str) {
    ui.add_space(4.);
    ui.label(theme::heading(label));
    ui.label(hint);
    ui.add_space(5.);
}
fn primary(ui: &mut Ui, label: &str) -> bool {
    ui.add(egui::Button::new(RichText::new(label).strong()).min_size(egui::vec2(120., 28.)))
        .clicked()
}
fn bar(ui: &mut Ui, value: &mut u64) {
    ui.horizontal(|ui| {
        ui.label("Start bar");
        let mut shown = *value + 1;
        if ui
            .add(egui::DragValue::new(&mut shown).range(1..=10000))
            .changed()
        {
            *value = shown - 1;
        }
    });
}

impl Lab {
    pub(super) fn panel(
        &mut self,
        ui: &mut Ui,
        p: &Project,
        track: Option<u64>,
        selection: Option<SelectedClip>,
    ) -> Option<Action> {
        if self.last != p.song_lab.harmony {
            self.last = p.song_lab.harmony;
            self.draft = self.last.unwrap_or_else(blank);
        }
        let selected = track.zip(selection);
        let midi = match selected {
            Some((t, SelectedClip::Midi(c))) if p.clip(t, c).is_some() => Some((t, c)),
            _ => None,
        };
        let audio = match selected {
            Some((t, SelectedClip::Audio(c))) if p.audio_clip(t, c).is_some() => Some((t, c)),
            _ => None,
        };
        if self.source != midi {
            self.source = midi;
            if let Some(c) = midi.and_then(|(t, c)| p.clip(t, c)) {
                let m = p.signature_map();
                let end = c.start_tick.saturating_add(c.length_ticks);
                let floor = m.bar_index(end);
                self.destination = floor
                    .saturating_add(u64::from(m.bar_tick(floor) < end))
                    .min(9999);
            }
        }
        ui.spacing_mut().item_spacing.y = 8.;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(theme::role::accent(), "PROTOTYPE");
            ui.label(
                track
                    .and_then(|t| p.track(t))
                    .map_or("No selected track", |t| t.name.as_str()),
            );
            if let Some((t, c)) = midi
                && let Some(group) = p.phrase_group(t, c)
            {
                ui.colored_label(
                    theme::role::accent(),
                    format!("Linked × {}", group.clips.len()),
                );
            }
        });
        ui.horizontal_wrapped(|ui| {
            for (tab, label) in [
                (Tab::Chords, "Chords"),
                (Tab::Links, "Phrases"),
                (Tab::Sounds, "Sounds"),
                (Tab::Follow, "Rhythm"),
                (Tab::Comps, "Comps"),
                (Tab::Tempo, "Tempo"),
                (Tab::Pitch, "Pitch"),
            ] {
                if ui.selectable_value(&mut self.tab, tab, label).clicked() {
                    self.message = Ok("Changes apply to this project. Use Undo to compare.");
                }
            }
        });
        ui.separator();
        let action = match self.tab {
            Tab::Chords => self.chords(ui),
            Tab::Links => self.links(ui, p, midi),
            Tab::Sounds => self.sounds(ui, track),
            Tab::Follow => self.follow(ui, p, midi),
            Tab::Comps => self.comps(ui, p, track),
            Tab::Tempo | Tab::Pitch => self.analysis(ui, audio),
        };
        ui.add_space(8.);
        ui.separator();
        match self.message {
            Ok(msg) => {
                ui.weak(msg);
            }
            Err(msg) => {
                ui.colored_label(ui.visuals().warn_fg_color, msg);
            }
        }
        action
    }

    fn chords(&mut self, ui: &mut Ui) -> Option<Action> {
        let existing = self.last.is_some();
        title(
            ui,
            "Chord track",
            "Set one chord per bar. Print bass and keys together, then edit either part in the piano roll.",
        );
        ui.add_enabled_ui(!existing, |ui| bar(ui, &mut self.draft.first_bar));
        ui.columns(4, |cols| {
            for (i, col) in cols.iter_mut().enumerate() {
                col.group(|ui| {
                    ui.weak(format!("BAR {}", self.draft.first_bar + i as u64 + 1));
                    let chord = &mut self.draft.chords[i];
                    ui.label(
                        RichText::new(chord_name(*chord))
                            .size(24.)
                            .strong()
                            .color(theme::role::accent()),
                    );
                    ui.add_enabled_ui(!self.draft.locked[i], |ui| {
                        ComboBox::from_id_salt(("root", i))
                            .width(64.)
                            .selected_text(ROOTS[chord.0 as usize])
                            .show_ui(ui, |ui| {
                                for (j, n) in ROOTS.iter().enumerate() {
                                    ui.selectable_value(&mut chord.0, j as u8, *n);
                                }
                            });
                        ui.checkbox(&mut chord.1, "Minor");
                    });
                    if let Some(old) = self.last
                        && ui.checkbox(&mut self.draft.locked[i], "Lock").changed()
                        && self.draft.locked[i]
                    {
                        *chord = old.chords[i];
                    }
                });
            }
        });
        ui.add_space(5.);
        if primary(
            ui,
            if existing {
                "Update unlocked bars"
            } else {
                "Print bass + keys"
            },
        ) {
            return Some(Action::Print(self.draft));
        }
        if existing {
            ui.label(
                "Lock a bar to keep custom playing. Detaching keeps the MIDI and clears the lane.",
            );
            if ui.button("Detach both parts").clicked() {
                return Some(Action::Detach);
            }
        }
        None
    }

    fn links(&mut self, ui: &mut Ui, p: &Project, pair: Option<Pair>) -> Option<Action> {
        title(
            ui,
            "Linked phrases",
            "Select a MIDI clip or step pattern. Note edits follow every linked placement. Trims, conflicting edits and shape changes break the link.",
        );
        let (t, c) = pair?;
        let clip = p.clip(t, c)?;
        ui.strong(&clip.name);
        bar(ui, &mut self.destination);
        if primary(ui, "Place linked") {
            return Some(Action::Place((t, c), self.destination));
        }
        if let Some(group) = p.phrase_group(t, c) {
            let meter = p.signature_map();
            let bars: Vec<_> = group
                .clips
                .iter()
                .filter_map(|&id| p.clip(t, id))
                .map(|c| (meter.bar_index(c.start_tick) + 1).to_string())
                .collect();
            ui.label(format!("Linked bars  ·  {}", bars.join(", ")));
            if ui.button("Make unique").clicked() {
                return Some(Action::Unique((t, c)));
            }
        }
        None
    }

    fn sounds(&mut self, ui: &mut Ui, track: Option<u64>) -> Option<Action> {
        title(
            ui,
            "Instrument library",
            "Loop a part and swap its synth and filter to audition in context. Add a track for the full patch, including its effects.",
        );
        ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Search bass, drums, keys…"));
        let query = self.filter.trim().to_lowercase();
        egui::ScrollArea::vertical()
            .id_salt("patches")
            .max_height(170.)
            .show(ui, |ui| {
                for role in Role::ALL {
                    if role.label().to_lowercase().contains(&query) {
                        ui.selectable_value(&mut self.role, role, role.label());
                    }
                }
            });
        ui.strong(self.role.label());
        if primary(ui, "Add patch track") {
            return Some(Action::New(self.role));
        }
        if let Some(t) = track
            && ui.button("Swap sound on selected track").clicked()
        {
            return Some(Action::Swap(t, self.role));
        }
        None
    }

    fn follow(&mut self, ui: &mut Ui, p: &Project, target: Option<Pair>) -> Option<Action> {
        title(
            ui,
            "Follow rhythm",
            "Select the MIDI part to move. Guide timing repeats from the clip start. Notes farther than a sixteenth away stay put.",
        );
        let target = target?;
        ui.strong(format!("Follower  ·  {}", p.clip(target.0, target.1)?.name));
        let meter = p.signature_map();
        let label = |t: &daw_core::Track, c: &daw_core::Clip| {
            format!(
                "{} / {} · bar {}",
                t.name,
                c.name,
                meter.bar_index(c.start_tick) + 1
            )
        };
        let name = self
            .guide
            .and_then(|(t, c)| Some(label(p.track(t)?, p.clip(t, c)?)));
        ComboBox::from_id_salt("guide")
            .selected_text(name.unwrap_or_else(|| "Choose a guide".into()))
            .show_ui(ui, |ui| {
                for t in &p.tracks {
                    for c in &t.clips {
                        if (t.id, c.id) != target {
                            ui.selectable_value(&mut self.guide, Some((t.id, c.id)), label(t, c));
                        }
                    }
                }
            });
        ui.checkbox(&mut self.kick, "Kicks only · MIDI 35 and 36");
        ui.add(
            egui::Slider::new(&mut self.strength, 0..=100)
                .suffix("%")
                .text("Strength"),
        );
        let g = arrange::Groove {
            guide: self.guide?,
            target,
            kick: self.kick,
            strength: self.strength,
        };
        match arrange::rhythm(p, g) {
            Ok(edits) => {
                ui.label(format!(
                    "{} of {} notes will move",
                    edits.len(),
                    p.clip(target.0, target.1)?.notes.len()
                ));
                if !edits.is_empty() && primary(ui, "Apply timing") {
                    return Some(Action::Follow(g));
                }
            }
            Err(reason) => {
                ui.label(reason);
            }
        }
        None
    }

    fn comps(&mut self, ui: &mut Ui, p: &Project, track: Option<u64>) -> Option<Action> {
        title(
            ui,
            "Named vocal comps",
            "Save all active audio take choices on the selected track. Swipe a different take in the timeline, then recall a version here.",
        );
        let track = track?;
        ui.add(
            egui::TextEdit::singleline(&mut self.name)
                .char_limit(40)
                .hint_text("Name this comp"),
        );
        if primary(ui, "Save comp") {
            return Some(Action::Save(track, self.name.clone()));
        }
        let mut action = None;
        for (i, c) in p
            .song_lab
            .comps
            .iter()
            .enumerate()
            .filter(|(_, c)| c.track == track)
        {
            ui.horizontal(|ui| {
                if ui.button("Recall").clicked() {
                    action = Some(Action::Recall(i, track));
                }
                ui.label(format!("{}  ·  {} stacks", c.name, c.choices.len()));
                if ui.small_button("Forget").clicked() {
                    action = Some(Action::Forget(i));
                }
            });
        }
        action
    }

    fn analysis(&mut self, ui: &mut Ui, audio: Option<Pair>) -> Option<Action> {
        let pitch = self.tab == Tab::Pitch;
        if pitch {
            title(
                ui,
                "Vocal pitch",
                "Select a dry solo recording up to 90 seconds. A correction splits out one sustained note and shifts it spectrally. Listen for artifacts.",
            );
        } else {
            title(
                ui,
                "Follow a performance",
                "Start with one unwarped recording at bar 1, up to 90 seconds. Analyze the whole clip for tempo drift. The first beat stays where it was played.",
            );
        }
        let pair = audio?;
        if self.job.is_some() {
            ui.spinner();
            return None;
        }
        if ui
            .button(if pitch {
                "Detect notes"
            } else {
                "Estimate tempo"
            })
            .clicked()
        {
            return Some(Action::Scan(pair, pitch));
        }
        let scan = self.scan.as_ref()?;
        if (scan.input.track, scan.input.clip.id) != pair {
            return None;
        }
        match &scan.result {
            Analysis::Tempo { bpm, points, phase } if !pitch => {
                ui.strong(format!(
                    "{bpm:.1} BPM  ·  {} changes  ·  first beat +{phase:.2} s",
                    points.len()
                ));
                for point in points.iter().take(8) {
                    ui.label(format!("Tick {}     {:.1} BPM", point.tick, point.bpm));
                }
                if primary(ui, "Set project tempo") {
                    return Some(Action::Map);
                }
            }
            Analysis::Pitch(notes) if pitch => {
                egui::ScrollArea::vertical()
                    .id_salt("notes")
                    .max_height(130.)
                    .show(ui, |ui| {
                        for (i, n) in notes.iter().enumerate() {
                            ui.selectable_value(
                                &mut self.selected,
                                i,
                                format!(
                                    "{:.2} – {:.2} s      {}     {:+.1} cents",
                                    n.start,
                                    n.end,
                                    n.reading.note_name(),
                                    n.reading.cents
                                ),
                            );
                        }
                    });
                ui.add(egui::Slider::new(&mut self.shift, -2..=2).text("Semitones"));
                ui.add(egui::Slider::new(&mut self.correction, 0.0..=1.0).text("Center pitch"));
                if primary(ui, "Tune selected note") {
                    return Some(Action::Tune);
                }
            }
            _ => {}
        }
        None
    }
}
