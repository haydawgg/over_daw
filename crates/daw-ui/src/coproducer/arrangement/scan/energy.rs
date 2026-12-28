//! Arrangement activity, independent of the audio device and sample files.
use super::*;

const MAX_BARS: u64 = 4096;

pub struct Flow {
    pub points: Vec<Point>,
    pub selected: usize,
    pub truncated: bool,
    pub incomplete: bool,
    budget: u64,
    cached: Option<(usize, Vec<Value>)>,
}

pub struct Point {
    pub tick: u64,
    pub section: usize,
    pub layers: usize,
    pub attacks: usize,
    pub score: f64,
    pub change: Option<f64>,
    pub steady: usize,
    targets: [Option<(u64, Bar)>; 2],
    seconds: f64,
    velocity: u64,
    last_track: Option<u64>,
}

fn opening(bar: &Bar) -> &[MidiNote] {
    let first = bar.notes[0].start_tick;
    &bar.notes[..bar.notes.partition_point(|n| n.start_tick == first)]
}

fn build(track: &Track, bar: &Bar, start: u64, meter: &SignatureMap) -> Option<Value> {
    let end = bar.local_start + (meter.bar_tick(bar.number + 1) - start);
    transitions::build(track, bar, end, meter.at(start).ticks_per_beat())
}

impl Point {
    pub fn choices(&self, project: &Project) -> Vec<Value> {
        let mut result = Vec::new();
        if let Some((id, bar)) = &self.targets[0]
            && let Some(track) = project.track(*id)
        {
            let actions = opening(bar)
                .iter()
                .map(|n| {
                    transitions::edit(track, bar, vec![n.id], "velocity", json!(n.velocity + 16))
                })
                .collect();
            result.push(transitions::batch(
                "Opening accent",
                track,
                "Raise the first attack by 16 velocity steps.",
                actions,
            ));
        }
        if let Some((id, bar)) = &self.targets[1]
            && let Some(track) = project.track(*id)
            && let Some(batch) = build(track, bar, self.tick, &project.signature_map())
        {
            result.push(batch);
        }
        result
    }
}

impl Flow {
    // Store only compact MIDI targets across the song. Retaining expanded
    // JSON actions for thousands of bars would dwarf the project itself.
    pub fn selected_choices(&mut self, project: &Project) -> &[Value] {
        if self
            .cached
            .as_ref()
            .is_none_or(|(index, _)| *index != self.selected)
        {
            self.cached = Some((self.selected, self.points[self.selected].choices(project)));
        }
        &self.cached.as_ref().unwrap().1
    }

    pub(super) fn new(project: &Project, meter: &SignatureMap) -> Self {
        let end = project.content_end_tick();
        let count = if end == 0 {
            0
        } else {
            meter.bar_index(end - 1) + 1
        };
        let tempo = project.tempo_map();
        let points = (0..count.min(MAX_BARS))
            .map(|i| {
                let tick = meter.bar_tick(i);
                Point {
                    tick,
                    section: project.markers.partition_point(|m| m.tick <= tick),
                    layers: 0,
                    attacks: 0,
                    score: 0.,
                    change: None,
                    steady: 0,
                    targets: Default::default(),
                    seconds: tempo.tick_to_seconds(meter.bar_tick(i + 1))
                        - tempo.tick_to_seconds(tick),
                    velocity: 0,
                    last_track: None,
                }
            })
            .collect();
        Self {
            points,
            selected: 0,
            truncated: count > MAX_BARS,
            incomplete: false,
            budget: 800_000,
            cached: None,
        }
    }

    // Charge both loop expansion and the number of bars touched by held
    // notes. A single long chord or audio region still counts as one layer.
    fn span(
        &mut self,
        meter: &SignatureMap,
        track: u64,
        start: u64,
        end: u64,
        velocity: Option<u8>,
    ) -> Option<()> {
        if start >= end {
            return Some(());
        }
        let first = meter.bar_index(start) as usize;
        let last = meter.bar_index(end - 1) as usize;
        self.budget = self.budget.checked_sub((last - first + 1) as u64)?;
        if let Some(v) = velocity {
            self.points[first].attacks += 1;
            self.points[first].velocity += u64::from(v);
        }
        for point in &mut self.points[first..=last] {
            if point.last_track != Some(track) {
                point.layers += 1;
                point.last_track = Some(track);
            }
        }
        Some(())
    }

    pub(super) fn count(&mut self, track: &Track, meter: &SignatureMap) {
        if !self.incomplete && self.count_track(track, meter).is_none() {
            self.incomplete = true;
        }
    }

    fn count_track(&mut self, track: &Track, meter: &SignatureMap) -> Option<()> {
        let stop = meter.bar_tick(self.points.len() as u64);
        for clip in track.playback_audio_clips() {
            self.budget = self.budget.checked_sub(1)?;
            if !clip.muted && clip.gain > 0. {
                self.span(
                    meter,
                    track.id,
                    clip.start_tick,
                    stop.min(clip.start_tick.saturating_add(clip.length_ticks)),
                    None,
                )?;
            }
        }
        if track.is_frozen() {
            return Some(());
        }
        for clip in &track.clips {
            let to = stop.saturating_sub(clip.start_tick).min(clip.length_ticks);
            if clip.muted || to == 0 || clip.notes.is_empty() {
                continue;
            }
            let cycles = if clip.looped {
                to.div_ceil(clip.loop_cycle_ticks().max(1))
            } else {
                1
            };
            if cycles > daw_core::MAX_LOOP_ITERATIONS_PER_CLIP {
                return None;
            }
            self.budget = self
                .budget
                .checked_sub(cycles.saturating_mul(clip.notes.len() as u64))?;
            for (note, a, b) in clip.note_occurrences_in(0, to) {
                self.span(
                    meter,
                    track.id,
                    clip.start_tick + a,
                    clip.start_tick + b.min(to),
                    Some(note.velocity),
                )?;
            }
        }
        Some(())
    }

    pub(super) fn offer(&mut self, track: &Track, bars: &[Bar], meter: &SignatureMap) {
        if self.incomplete {
            return;
        }
        for bar in bars {
            let Some(point) = self.points.get_mut(bar.number as usize) else {
                break;
            };
            if bar.notes.len() > 16 {
                continue;
            }
            // Preserve the velocity balance within the first attack.
            if point.targets[0].is_none() && opening(bar).iter().all(|n| n.velocity <= 111) {
                point.targets[0] = Some((track.id, bar.clone()));
            }
            if point.targets[1].is_none() && build(track, bar, point.tick, meter).is_some() {
                point.targets[1] = Some((track.id, bar.clone()));
            }
        }
    }

    pub(super) fn finish(&mut self) {
        if self.incomplete {
            return;
        }
        let mut previous = 0.;
        let mut baseline = 0.;
        let mut run = 0;
        let mut peak = 0.;
        let mut longest = 3;
        let mut biggest_drop = 0.;
        for (i, p) in self.points.iter_mut().enumerate() {
            // Each attack at velocity 100 contributes one unit per second.
            p.score = p.layers as f64 + p.velocity as f64 / (100. * p.seconds.max(0.001));
            if previous > 0. {
                p.change = Some((p.score - previous) / previous);
            }
            previous = p.score;
            if p.score == 0. {
                run = 0;
                continue;
            }
            if run == 0 || (p.score - baseline).abs() > baseline * 0.05 {
                baseline = p.score;
                run = 0;
            }
            run += 1;
            p.steady = run;
            let drop = -p.change.unwrap_or_default();
            if drop >= 0.20 && drop > biggest_drop {
                biggest_drop = drop;
                self.selected = i;
            } else if biggest_drop == 0. && run > longest {
                longest = run;
                self.selected = i;
            } else if biggest_drop == 0. && longest == 3 && p.score > peak {
                peak = p.score;
                self.selected = i;
            }
        }
    }
}
