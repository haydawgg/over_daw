//! The Shape row: chord voicing, strum, flam and feel, heard while dragging.
//! Every control works from the notes as they were when the row last started
//! over, so moving one back to zero undoes exactly what it did.
use super::*;
use std::collections::BTreeMap;

/// Notes this close together were played as one chord.
const CHORD_TICKS: u64 = daw_core::PPQ as u64 / 8;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Amounts {
    /// Inversions up or down.
    voicing: f32,
    /// Drop the second-highest note of each chord an octave.
    open: bool,
    /// After the first chord, invert each one to move as little as possible.
    smooth: bool,
    /// Steps along the highlighted scale.
    degrees: f32,
    /// Ticks between a chord's notes, negative from the top down.
    strum: f32,
    /// Ticks a quiet extra hit comes before each note.
    flam: f32,
    /// Random timing, in ticks either way, and velocity.
    timing: f32,
    velocity: f32,
}

/// The notes the row works from, and what it made of them.
#[derive(Debug, Default)]
pub(super) struct Shape {
    clip: (u64, u64),
    ids: Vec<u64>,
    base: Vec<MidiNote>,
    base_controls: Vec<daw_core::MidiControlPoint>,
    made: Vec<MidiNote>,
    amounts: Amounts,
    /// The extra hit's id for each note, so dragging doesn't use up ids.
    graces: BTreeMap<u64, u64>,
}

/// Moves the lowest note up an octave for each step, or the highest down.
fn invert(pitches: &mut [u8], steps: i32) {
    for _ in 0..steps.unsigned_abs() {
        let up = steps > 0;
        let ends = pitches.iter().copied().enumerate();
        let Some((at, from)) = (if up {
            ends.min_by_key(|&(_, p)| p)
        } else {
            ends.max_by_key(|&(_, p)| p)
        }) else {
            return;
        };
        let mut to = i16::from(from);
        // Skip an octave the chord already has.
        while to == i16::from(from) || pitches.iter().any(|&p| i16::from(p) == to) {
            to += if up { 12 } else { -12 };
        }
        let Some(to) = u8::try_from(to).ok().filter(|p| *p <= 127) else {
            return;
        };
        pitches[at] = to;
    }
}

fn open_up(pitches: &mut [u8]) {
    if pitches.len() < 3 {
        return;
    }
    let mut order: Vec<usize> = (0..pitches.len()).collect();
    order.sort_by_key(|&i| pitches[i]);
    let second = order[order.len() - 2];
    if let Some(low) = pitches[second].checked_sub(12)
        && !pitches.contains(&low)
    {
        pitches[second] = low;
    }
}

/// How far the voices travel between two chords.
fn travel(a: &[u8], b: &[u8]) -> u32 {
    let nearest = |from: &[u8], to: &[u8]| -> u32 {
        from.iter()
            .map(|p| to.iter().map(|q| u32::from(p.abs_diff(*q))).min())
            .map(Option::unwrap_or_default)
            .sum()
    };
    nearest(a, b) + nearest(b, a)
}

/// New pitches for `chords`, each in its notes' own order.
fn voice(chords: &mut [Vec<u8>], amounts: &Amounts, scale: Option<(u8, ScaleKind)>) {
    let degrees = amounts.degrees.round() as i32;
    if let Some((root, kind)) = scale {
        for pitch in chords.iter_mut().flatten() {
            for _ in 0..degrees.unsigned_abs() {
                *pitch = next_scale_pitch(*pitch, root, kind, degrees > 0);
            }
        }
    }
    let mut previous: Option<Vec<u8>> = None;
    // One note is a melody, not a chord: leave its octave alone.
    for chord in chords.iter_mut().filter(|c| c.len() > 1) {
        match previous.as_ref().filter(|_| amounts.smooth) {
            Some(last) => {
                let best = (-6..=6_i32)
                    .map(|steps| {
                        let mut tried = chord.clone();
                        invert(&mut tried, steps);
                        if amounts.open {
                            open_up(&mut tried);
                        }
                        (travel(last, &tried), steps.abs(), tried)
                    })
                    .min_by_key(|(far, steps, _)| (*far, *steps));
                if let Some((_, _, tried)) = best {
                    *chord = tried;
                }
            }
            None => {
                invert(chord, amounts.voicing.round() as i32);
                if amounts.open {
                    open_up(chord);
                }
            }
        }
        previous = Some(chord.clone());
    }
}

impl Shape {
    /// Rewrites the clip's notes from the originals. `false` if it is gone.
    fn apply(&mut self, project: &mut Project, scale: Option<(u8, ScaleKind)>) -> bool {
        let (track, clip_id) = self.clip;
        let amounts = self.amounts;
        let channel = project.track(track).map_or(0, |t| t.midi_output_channel);
        let picked = |n: &MidiNote| self.ids.is_empty() || self.ids.contains(&n.id);
        let mut notes = self.base.clone();
        let mut order: Vec<usize> = (0..notes.len()).filter(|&i| picked(&notes[i])).collect();
        order.sort_by_key(|&i| (notes[i].start_tick, notes[i].pitch));
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for i in order {
            match groups.last_mut() {
                Some(g) if notes[i].start_tick - notes[g[0]].start_tick < CHORD_TICKS => g.push(i),
                _ => groups.push(vec![i]),
            }
        }
        let mut chords: Vec<Vec<u8>> = groups
            .iter()
            .map(|g| g.iter().map(|&i| notes[i].pitch).collect())
            .collect();
        voice(&mut chords, &amounts, scale);
        let strum = amounts.strum.round() as i64;
        for (group, chord) in groups.iter().zip(&chords) {
            for (&i, &pitch) in group.iter().zip(chord) {
                notes[i].pitch = pitch;
            }
            let mut voices = group.clone();
            voices.sort_by_key(|&i| notes[i].pitch);
            if strum < 0 {
                voices.reverse();
            }
            for (voice, &i) in voices.iter().enumerate() {
                let note = &mut notes[i];
                // A short note keeps at least one tick.
                let late = (voice as u64 * strum.unsigned_abs())
                    .min(note.duration_ticks.saturating_sub(1));
                note.start_tick += late;
                note.duration_ticks -= late;
            }
        }
        let Some(clip) = project.clip_mut(track, clip_id) else {
            return false;
        };
        clip.notes = notes;
        project.humanize_notes(
            track,
            clip_id,
            &self.ids,
            amounts.timing.round() as u64,
            amounts.velocity.round() as u8,
            1,
        );
        let flam = amounts.flam.round() as u64;
        if flam > 0 {
            for note in self.base.iter().filter(|n| picked(n)) {
                let graces = &mut self.graces;
                graces
                    .entry(note.id)
                    .or_insert_with(|| project.allocate_id());
            }
        }
        let Some(clip) = project.clip_mut(track, clip_id) else {
            return false;
        };
        clip.control_events = self.base_controls.clone();
        let moves: Vec<_> = (self.base.iter())
            .filter_map(|old| {
                let new = clip.notes.iter().find(|n| n.id == old.id)?;
                (new != old).then_some((*old, *new))
            })
            .collect();
        // Pressure is matched against where its notes were.
        let shaped = std::mem::replace(&mut clip.notes, self.base.clone());
        move_poly_pressure(clip, &moves, channel);
        clip.notes = shaped;
        if flam > 0 {
            let hits: Vec<_> = (clip.notes.iter())
                .filter(|n| picked(n))
                .filter_map(|n| {
                    Some(MidiNote {
                        id: *self.graces.get(&n.id)?,
                        // The first beat has no room for a hit before it.
                        start_tick: n.start_tick.checked_sub(flam)?,
                        duration_ticks: (flam * 3 / 4).max(1),
                        velocity: (u16::from(n.velocity) * 11 / 20).max(1) as u8,
                        ..*n
                    })
                })
                .collect();
            clip.notes.extend(hits);
        }
        self.made = clip.notes.clone();
        true
    }
}

impl PianoRollView {
    pub(super) fn draw_shape_row(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        clip_key: (u64, u64),
        editor_focus: &mut EditorFocus,
        out: &mut PianoRollOutput,
    ) {
        let Some(clip) = project.clip(clip_key.0, clip_key.1) else {
            return;
        };
        // Another clip or selection, an Undo or any other edit starts over.
        let shape = self.shape.get_or_insert_default();
        if shape.clip != clip_key || shape.ids != self.selected_notes || shape.made != clip.notes {
            *shape = Shape {
                clip: clip_key,
                ids: self.selected_notes.clone(),
                base: clip.notes.clone(),
                base_controls: clip.control_events.clone(),
                made: clip.notes.clone(),
                ..Default::default()
            };
        }
        let before = shape.amounts;
        let scale = self.scale;
        let tempo = project.tempo_map();
        let ms_per_tick =
            60_000.0 / (tempo.bpm_at_tick(clip.start_tick) * f64::from(daw_core::PPQ));
        let ms = |ticks: f32| format!("{:.0} ms", f64::from(ticks.abs()) * ms_per_tick);
        let narrow = ui.available_width() < 1_150.0;
        let (bar_width, value_width) = if narrow { (34.0, 34.0) } else { (72.0, 44.0) };
        let mut close = false;
        // The × has its own place at the right end, whatever wraps before it.
        ui.horizontal_top(|ui| {
        let room = egui::vec2(ui.available_width() - 28.0, ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(room, egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true), |ui| {
            ui.spacing_mut().item_spacing.x = if narrow { 4.0 } else { 5.0 };
            let scope = if narrow {
                "Shape".to_owned()
            } else if shape.ids.is_empty() {
                "Shape clip".to_owned()
            } else {
                format!("Shape {}", clipboard::count_label(shape.ids.len(), "note"))
            };
            ui.label(egui::RichText::new(scope).color(role::accent()));
            let a = &mut shape.amounts;
            let mut slider = |ui: &mut egui::Ui,
                              name: &str,
                              value: &mut f32,
                              range: std::ops::RangeInclusive<f32>,
                              shown: &dyn Fn(f32) -> String,
                              tip: &str| {
                // Kept together, so a wrapped row never splits a control.
                ui.horizontal(|ui| {
                    ui.weak(if narrow { name.trim_end_matches(" step") } else { name });
                    let bar = if *range.start() < 0.0 {
                        theme::Slider::bipolar(value, range)
                    } else {
                        theme::Slider::new(value, range)
                    };
                    let r = ui
                        .add(bar.width(bar_width).step_by(1.0).label(name).reset(0.0))
                        .on_hover_text(tip);
                    crate::track_slider_undo(&r, &mut out.gesture_active, &mut out.discrete_edited);
                    ui.add_sized(
                        [value_width, 16.0],
                        egui::Label::new(
                            egui::RichText::new(shown(*value))
                                .size(12.0)
                                .color(theme::palette::text_muted()),
                        ),
                    );
                });
            };
            let whole = |v: f32| match v.round() as i32 {
                0 => "0".to_owned(),
                n => format!("{n:+}"),
            };
            slider(
                ui,
                "Voicing",
                &mut a.voicing,
                -6.0..=6.0,
                &whole,
                "Move each chord's lowest note up an octave, or its highest down, one step at a time",
            );
            if scale.is_some() {
                slider(
                    ui,
                    "Scale step",
                    &mut a.degrees,
                    -7.0..=7.0,
                    &whole,
                    "Move the notes along the highlighted scale",
                );
            }
            slider(
                ui,
                "Strum",
                &mut a.strum,
                -120.0..=120.0,
                &|v| match v.round() as i32 {
                    0 => "Off".to_owned(),
                    n if n < 0 => format!("↓ {}", ms(v)),
                    _ => format!("↑ {}", ms(v)),
                },
                "Time between a chord's notes: right from the lowest up, left from the highest down",
            );
            slider(
                ui,
                "Flam",
                &mut a.flam,
                0.0..=120.0,
                &|v| if v < 0.5 { "Off".to_owned() } else { ms(v) },
                "A quieter extra hit just before each note",
            );
            slider(
                ui,
                "Loosen",
                &mut a.timing,
                0.0..=60.0,
                &|v| if v < 0.5 { "Off".to_owned() } else { format!("±{}", ms(v)) },
                "Move notes slightly early or late",
            );
            slider(
                ui,
                "Velocity",
                &mut a.velocity,
                0.0..=40.0,
                &|v| if v < 0.5 { "Off".to_owned() } else { format!("±{v:.0}") },
                "Make some notes slightly softer or louder",
            );
            for (on, name, tip) in [
                (
                    &mut a.open,
                    "Open",
                    "Drop each chord's second-highest note an octave for a wider sound",
                ),
                (
                    &mut a.smooth,
                    "Smooth",
                    "Invert each chord after the first so its notes move as little as possible",
                ),
            ] {
                if ui
                    .add(
                        Button::new(name)
                            .small()
                            .toggled(*on, role::accent(), OnStyle::Tint)
                            .tooltip(tip),
                    )
                    .clicked()
                {
                    *on = !*on;
                    out.discrete_edited = true;
                }
            }
            if ui
                .add_enabled(*a != Amounts::default(), Button::new("Reset").small())
                .clicked()
            {
                *a = Amounts::default();
                out.discrete_edited = true;
            }
        });
            close = ui
                .add(
                    Button::icon(Icon::Close)
                        .small()
                        .kind(Kind::Ghost)
                        .tooltip("Hide the Shape row. Your changes stay"),
                )
                .clicked();
        });
        if shape.amounts != before {
            *editor_focus = EditorFocus::PianoRoll;
            if shape.apply(project, scale) {
                out.sequence_dirty = true;
            }
        }
        if close {
            self.show_shape = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaped(
        notes: &[(u8, u64)],
        amounts: Amounts,
        scale: Option<(u8, ScaleKind)>,
    ) -> Vec<MidiNote> {
        let mut project = crate::blank_project();
        let track = project.tracks[0].id;
        let clip = project.tracks[0].clips[0].id;
        project.clip_mut(track, clip).unwrap().length_ticks = 7_680;
        for &(pitch, start) in notes {
            project
                .add_note(track, clip, pitch, 100, start, 480)
                .unwrap();
        }
        let base = project.clip(track, clip).unwrap().notes.clone();
        let mut shape = Shape {
            clip: (track, clip),
            made: base.clone(),
            base: base.clone(),
            amounts,
            ..Default::default()
        };
        assert!(shape.apply(&mut project, scale));
        let made = project.clip(track, clip).unwrap().notes.clone();
        // Applying twice changes nothing, and zero gives the originals back.
        assert!(shape.apply(&mut project, scale));
        assert_eq!(project.clip(track, clip).unwrap().notes, made);
        shape.amounts = Amounts::default();
        assert!(shape.apply(&mut project, scale));
        assert_eq!(project.clip(track, clip).unwrap().notes, base);
        made
    }

    fn pitches(notes: &[MidiNote]) -> Vec<u8> {
        notes.iter().map(|n| n.pitch).collect()
    }

    const C_THEN_F: [(u8, u64); 6] = [(60, 0), (64, 0), (67, 0), (65, 960), (69, 960), (72, 960)];

    #[test]
    fn voicing_open_and_smooth_move_chords_and_leave_melodies() {
        let voiced = |voicing, open, smooth| {
            let amounts = Amounts {
                voicing,
                open,
                smooth,
                ..Default::default()
            };
            pitches(&shaped(&C_THEN_F, amounts, None))
        };
        assert_eq!(voiced(1.0, false, false), [72, 64, 67, 77, 69, 72]);
        assert_eq!(voiced(-1.0, false, false), [60, 64, 55, 65, 69, 60]);
        assert_eq!(voiced(0.0, true, false), [60, 52, 67, 65, 57, 72]);
        // F comes down to C F A, next to C E G.
        assert_eq!(voiced(0.0, false, true), [60, 64, 67, 65, 69, 60]);
        let up = Amounts {
            voicing: 3.0,
            ..Default::default()
        };
        assert_eq!(pitches(&shaped(&[(60, 0), (62, 480)], up, None)), [60, 62]);
        let step = Amounts {
            degrees: 1.0,
            ..Default::default()
        };
        assert_eq!(
            pitches(&shaped(&C_THEN_F, step, Some((0, ScaleKind::Major)))),
            [62, 65, 69, 67, 71, 74],
            "C to Dm, F to G"
        );
    }

    #[test]
    fn inversions_stop_at_the_ends_of_the_keyboard() {
        let mut high = [120, 124, 127];
        invert(&mut high, 5);
        assert_eq!(high, [120, 124, 127]);
        let mut octaves = [48, 60];
        invert(&mut octaves, 1);
        assert_eq!(octaves, [72, 60], "never doubles a note it already has");
    }

    #[test]
    fn strum_and_flam_keep_ends_and_skip_the_first_beat() {
        let amounts = Amounts {
            strum: -30.0,
            flam: 40.0,
            ..Default::default()
        };
        let made = shaped(&[(60, 0), (64, 0), (67, 0), (62, 960)], amounts, None);
        let at: Vec<_> = made
            .iter()
            .map(|n| (n.pitch, n.start_tick, n.end_tick()))
            .collect();
        assert_eq!(
            at[..4],
            [(60, 60, 480), (64, 30, 480), (67, 0, 480), (62, 960, 1_440)]
        );
        let graces: Vec<_> = made[4..]
            .iter()
            .map(|n| (n.pitch, n.start_tick, n.velocity))
            .collect();
        assert_eq!(graces, [(60, 20, 55), (62, 920, 55)]);
    }
}
