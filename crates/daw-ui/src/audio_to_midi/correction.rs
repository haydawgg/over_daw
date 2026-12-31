//! A private draft for one transcription. Nothing reaches the project until
//! the user accepts it. Region detection owns only its immutable audio snapshot.
use super::*;
use crate::theme::{self, palette, role};
use daw_transcribe::{TranscribedNote as Note, review::SourceAudio};
use egui::{Rect, Sense, pos2, vec2};

type Span = (f64, f64);
type Notes = Vec<Note>;
type Controls = Vec<(f64, daw_core::MidiControlKind, i16)>;
type Snapshot = (Notes, Notes, Controls);

struct Detection {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<daw_transcribe::MelodicOutput, String>>,
}
impl Drop for Detection {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) struct Editor {
    index: usize,
    source: Arc<SourceAudio>,
    mix: Arc<SourceAudio>,
    locks: Notes,
    looping: bool,
    playing_notes: bool,
    spectrum: bool,
    heat: Option<(Span, Vec<Vec<f32>>)>,
    kind: MidiStemKind,
    notes: Notes,
    selected: Option<usize>,
    controls: Controls,
    past: Vec<Snapshot>,
    future: Vec<Snapshot>,
    view: Span,
    region: Span,
    anchor: Option<f64>,
    inspector_drag: bool,
    history_trimmed: bool,
    drag: Option<(usize, Note, bool)>,
    low: u8,
    high: u8,
    threshold: f32,
    job: Option<Detection>,
    candidate: Option<Notes>,
    candidate_controls: Controls,
    additions: bool,
    message: Option<String>,
    preview: Option<(f64, Span)>,
}

#[derive(Default)]
enum Action {
    #[default]
    None,
    Play(bool),
    Stop,
    Accept,
    Discard,
}

impl Editor {
    pub(super) fn new(result: &ImportResult, index: usize) -> Option<Self> {
        let stem = result.stems.get(index)?;
        let mix = result.source_audio.clone()?;
        let source = mix
            .stems
            .get(&stem.kind)
            .cloned()
            .unwrap_or_else(|| mix.clone());
        if source.samples.is_empty() || source.rate == 0 {
            return None;
        }
        let end = source.samples.len() as f64 / source.rate as f64;
        let mut notes = stem.notes.clone();
        notes.retain(|n| {
            n.start_secs.is_finite()
                && n.end_secs.is_finite()
                && n.end_secs > n.start_secs
                && n.start_secs >= 0.
                && n.start_secs < end
        });
        for n in &mut notes {
            n.end_secs = n.end_secs.min(end);
        }
        let selected = notes
            .iter()
            .position(|n| n.confidence.is_some_and(|s| s < 0.5))
            .or_else(|| (!notes.is_empty()).then_some(0));
        let start =
            (selected.map_or(0., |i| notes[i].start_secs) - 2.).clamp(0., (end - 10.).max(0.));
        let initial_threshold = source
            .settings
            .map_or(0.38, |(_, cfg, _)| cfg.onset_threshold);
        let mut editor = Self {
            index,
            source,
            mix,
            locks: vec![],
            looping: false,
            playing_notes: false,
            spectrum: false,
            heat: None,
            kind: stem.kind,
            notes,
            selected,
            controls: stem.control_events.clone(),
            past: vec![],
            future: vec![],
            view: (start, (start + 10.).min(end)),
            region: (start, (start + 4.).min(end)),
            anchor: None,
            inspector_drag: false,
            history_trimmed: false,
            drag: None,
            low: 36,
            high: 72,
            threshold: initial_threshold,
            job: None,
            candidate: None,
            candidate_controls: vec![],
            additions: false,
            message: None,
            preview: None,
        };
        editor.fit_pitch();
        Some(editor)
    }

    fn duration(&self) -> f64 {
        self.source.samples.len() as f64 / self.source.rate as f64
    }
    fn fit_pitch(&mut self) {
        let mut min = 127u8;
        let mut max = 0u8;
        for n in self.notes.iter().chain(self.candidate.iter().flatten()) {
            if n.end_secs > self.view.0 && n.start_secs < self.view.1 {
                min = min.min(n.pitch);
                max = max.max(n.pitch);
            }
        }
        if min > max {
            (min, max) = (48, 72);
        }
        self.low = min.saturating_sub(3).min(110);
        self.high = max.saturating_add(3).max(self.low + 16).min(127);
    }
    fn checkpoint(&mut self) {
        let limit = (250_000 / (self.controls.len() + self.notes.len() + self.locks.len()).max(1))
            .clamp(1, 32);
        while self.past.len() >= limit {
            self.history_trimmed = true;
            self.past.remove(0);
        }
        self.past.push((
            self.notes.clone(),
            self.locks.clone(),
            self.controls.clone(),
        ));
        self.future.clear();
    }
    fn history(&mut self, redo: bool) {
        let (src, dst) = if redo {
            (&mut self.future, &mut self.past)
        } else {
            (&mut self.past, &mut self.future)
        };
        if let Some((notes, locks, controls)) = src.pop() {
            dst.push((
                std::mem::replace(&mut self.notes, notes),
                std::mem::replace(&mut self.locks, locks),
                std::mem::replace(&mut self.controls, controls),
            ));
            self.selected = None;
            self.fit_pitch();
        }
    }
    fn clean_region(&mut self) {
        let mut ordered = self.notes.clone();
        ordered.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        let mut keep = Vec::<Note>::new();
        let mut last = [None::<usize>; 128];
        for n in ordered {
            let slot = n.pitch.min(127) as usize;
            if n.start_secs < self.region.0
                || n.start_secs >= self.region.1
                || self.locks.contains(&n)
            {
                last[slot] = None;
                keep.push(n);
                continue;
            }
            if self.protected(&n) && n.confidence.is_some_and(|s| s < 0.5) {
                continue;
            }
            if let Some(i) = last[slot] {
                let prev = &mut keep[i];
                let duplicate =
                    n.start_secs - prev.start_secs < 0.028 && n.start_secs < prev.end_secs;
                let fragment = self.kind != MidiStemKind::Drums
                    && n.start_secs - prev.end_secs < 0.025
                    && n.duration_secs() < 0.09
                    && n.confidence.is_some_and(|s| s < 0.4)
                    && n.velocity < prev.velocity;
                if duplicate || fragment {
                    prev.end_secs = prev.end_secs.max(n.end_secs);
                    prev.velocity = prev.velocity.max(n.velocity);
                    prev.confidence = if prev.confidence > n.confidence {
                        prev.confidence
                    } else {
                        n.confidence
                    };
                    continue;
                }
            }
            last[slot] = Some(keep.len());
            keep.push(n);
        }
        let removed = self.notes.len() - keep.len();
        if removed > 0 {
            self.checkpoint();
            self.notes = keep;
            self.selected = None;
            self.prune_curves();
        }
        self.message = Some(format!("Cleaned {removed} duplicate or fragmented notes."));
    }
    fn regenerate(&mut self, additions: bool) {
        self.additions = additions;
        let source = self.source.clone();
        let span = self.region;
        let kind = self.kind;
        let original = source.settings.map(|(_, cfg, _)| cfg).unwrap_or_default();
        let threshold = if additions {
            self.threshold * 0.72
        } else {
            self.threshold
        };
        let cfg = TranscriptionConfig {
            onset_threshold: threshold,
            frame_threshold: (original.frame_threshold * threshold
                / original.onset_threshold.max(0.01))
            .min(1.),
            ..original
        };
        let flag = Arc::new(AtomicBool::new(false));
        let cancel = flag.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.message = None;
        match std::thread::Builder::new()
            .name("overdaw-region".into())
            .spawn(move || {
                let _ = tx.send(
                    source
                        .analyze_detailed(
                            kind,
                            if additions {
                                (span.0 - 0.4, span.1 + 0.4)
                            } else {
                                span
                            },
                            &cfg,
                            &flag,
                        )
                        .map_err(|e| e.to_string()),
                );
            }) {
            Ok(_) => self.job = Some(Detection { cancel, rx }),
            Err(e) => self.message = Some(e.to_string()),
        }
    }
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        let result = match job.rx.try_recv() {
            Ok(v) => v,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(40));
                return;
            }
            Err(_) => Err("Region worker stopped".into()),
        };
        self.job = None;
        match result {
            Ok(output) => {
                self.message = output.warning;
                self.candidate_controls = output.control_events;
                let mut notes = output.notes;
                notes.retain(|n| !self.protected(n));
                if self.additions {
                    notes.retain_mut(|n| {
                        n.end_secs = n.end_secs.min(self.region.1);
                        n.start_secs >= self.region.0
                            && n.start_secs < self.region.1
                            && n.end_secs > n.start_secs
                            && !self.notes.iter().any(|m| {
                                let overlaps =
                                    m.start_secs < n.end_secs && n.start_secs < m.end_secs;
                                let simultaneous = (m.start_secs - n.start_secs).abs() < 0.045;
                                (m.pitch == n.pitch && (simultaneous || overlaps))
                                    || (self.source.settings.is_some_and(|(_, _, solo)| solo)
                                        && overlaps)
                                    || (self.kind != MidiStemKind::Drums
                                        && simultaneous
                                        && matches!(
                                            n.pitch.checked_sub(m.pitch),
                                            Some(12 | 19 | 24)
                                        )
                                        && n.velocity < m.velocity / 2)
                            })
                    });
                }
                for n in &notes {
                    self.low = self.low.min(n.pitch);
                    self.high = self.high.max(n.pitch);
                }
                self.candidate = Some(notes);
            }
            Err(err) => self.message = Some(err),
        }
    }
    // Only isolated notes own a channel pitch curve. A reset at an
    // abutting boundary belongs to the preceding note.
    fn move_curve(&mut self, old: Note, new: Option<Note>) {
        if self.controls.is_empty()
            || self
                .notes
                .iter()
                .any(|n| *n != old && n.start_secs < old.end_secs && n.end_secs > old.start_secs)
        {
            return;
        }
        self.controls.retain_mut(|(at, kind, value)| {
            if *kind != daw_core::MidiControlKind::PitchBend
                || *at < old.start_secs
                || *at > old.end_secs
                || (*at == old.start_secs && *value == 0)
                || (*at == old.end_secs && *value != 0)
            {
                return true;
            }
            let Some(n) = new else { return false };
            let fraction = (*at - old.start_secs) / old.duration_secs().max(1e-9);
            *at = n.start_secs + n.duration_secs() * fraction;
            true
        });
        self.controls.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    fn prune_curves(&mut self) {
        if self.controls.is_empty() {
            return;
        }
        let mut spans: Vec<_> = self
            .notes
            .iter()
            .map(|n| (n.start_secs, n.end_secs))
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut end = 0f64;
        for span in &mut spans {
            end = end.max(span.1);
            span.1 = end;
        }
        self.controls.retain(|&(time, kind, value)| {
            if kind != daw_core::MidiControlKind::PitchBend {
                return true;
            }
            let stop = spans.partition_point(|&(start, _)| start <= time);
            stop > 0 && (time < spans[stop - 1].1 || value == 0 && time == spans[stop - 1].1)
        });
    }

    fn protected(&self, n: &Note) -> bool {
        self.locks
            .iter()
            .any(|l| l.pitch == n.pitch && l.start_secs < n.end_secs && n.start_secs < l.end_secs)
    }

    fn accept_bends(&mut self, n: Note) {
        use daw_core::MidiControlKind::PitchBend;
        if self
            .notes
            .iter()
            .any(|m| *m != n && m.start_secs < n.end_secs && m.end_secs > n.start_secs)
        {
            return;
        }
        let mut last = 0;
        for &(at, kind, value) in &self.candidate_controls {
            if kind == PitchBend
                && at >= n.start_secs
                && at < n.end_secs
                && (at != n.start_secs || value != 0)
            {
                self.controls.push((at, kind, value));
                last = value;
            }
        }
        if last != 0 {
            self.controls.push((n.end_secs, PitchBend, 0));
        }
    }
    fn accept_one(&mut self, i: usize) {
        let Some(candidate) = self.candidate.as_mut() else {
            return;
        };
        let n = candidate.remove(i);
        self.checkpoint();
        self.notes.retain(|m| {
            m.start_secs < self.region.0
                || m.start_secs >= self.region.1
                || m.pitch != n.pitch
                || m.end_secs <= n.start_secs
                || m.start_secs >= n.end_secs
        });
        self.prune_curves();
        self.notes.push(n);
        self.accept_bends(n);
        self.controls.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.locks.push(n);
        if let Some(rest) = &mut self.candidate {
            rest.retain(|m| {
                m.pitch != n.pitch || m.end_secs <= n.start_secs || m.start_secs >= n.end_secs
            });
        }
        self.selected = Some(self.notes.len() - 1);
    }

    fn replace(&mut self) {
        let Some(new) = self.candidate.take() else {
            return;
        };
        self.checkpoint();
        self.notes.retain(|n| {
            self.additions
                || self.locks.contains(n)
                || n.start_secs < self.region.0
                || n.start_secs >= self.region.1
        });
        self.prune_curves();
        self.notes.extend_from_slice(&new);
        if !self.candidate_controls.is_empty() {
            for n in new {
                self.accept_bends(n);
            }
            self.controls.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        self.notes
            .sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        self.selected = None;
        self.fit_pitch();
    }

    fn audition(&self, tones: bool) -> daw_core::DecodedAudio {
        let (start, end) = self.region;
        let rate = self.source.rate;
        let samples = self.source.interval(start, end);
        let mut data = if tones {
            vec![0.; samples.len()]
        } else {
            samples.to_vec()
        };
        if tones {
            let mut budget = rate as usize * 120;
            for n in self
                .notes
                .iter()
                .filter(|n| {
                    self.additions
                        || self.candidate.is_none()
                        || self.locks.contains(n)
                        || n.start_secs < start
                })
                .chain(self.candidate.iter().flatten())
                .filter(|n| n.start_secs < end && n.end_secs > start)
            {
                let offset = ((n.start_secs - start).max(0.) * rate as f64) as usize;
                let len = (((n.end_secs.min(end) - n.start_secs.max(start)) * rate as f64)
                    as usize)
                    .min(data.len().saturating_sub(offset))
                    .min(budget);
                if len == 0 {
                    continue;
                }
                budget -= len;
                let step = std::f32::consts::TAU * 440. * 2f32.powf((n.pitch as f32 - 69.) / 12.)
                    / rate as f32;
                for (i, s) in data[offset..offset + len].iter_mut().enumerate() {
                    let envelope = (i.min(len - i) as f32 / 96.).min(1.);
                    *s += 0.22 * (n.velocity as f32 / 127.) * envelope * (i as f32 * step).sin();
                }
                if budget == 0 {
                    break;
                }
            }
        }
        let count = data.len();
        for (i, s) in data.iter_mut().enumerate() {
            *s = s.clamp(-1., 1.) * (i.min(count - i) as f32 / 64.).min(1.);
        }
        daw_core::DecodedAudio::from_channels(rate, data.clone(), data, vec![])
    }

    fn ui(&mut self, ui: &mut egui::Ui, title: &str, clip: bool, now: f64) -> Action {
        self.poll(ui.ctx());
        let mut action = Action::None;
        let locked = self.job.is_some() || self.candidate.is_some();
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::heading("Correct notes").size(20.0));
            ui.weak(format!("{}  ·  {} notes", title, self.notes.len()));
            let start = self.selected.map_or(0, |i| i + 1);
            if ui
                .add_enabled(
                    !locked
                        && self
                            .notes
                            .iter()
                            .any(|n| n.confidence.is_some_and(|s| s < 0.5)),
                    egui::Button::new("Next low confidence"),
                )
                .clicked()
                && let Some(i) = (start..self.notes.len())
                    .chain(0..start)
                    .find(|&i| self.notes[i].confidence.is_some_and(|s| s < 0.5))
            {
                self.selected = Some(i);
                let a = (self.notes[i].start_secs - 0.5).max(0.);
                self.region = (a, (a + 3.).min(self.duration()));
                self.view = ((a - 2.).max(0.), (a + 6.).min(self.duration()));
                self.fit_pitch();
            }
            if ui
                .add_enabled(!locked && !self.past.is_empty(), egui::Button::new("Undo"))
                .clicked()
            {
                self.history(false);
            }
            if ui
                .add_enabled(
                    !locked && !self.future.is_empty(),
                    egui::Button::new("Redo"),
                )
                .clicked()
            {
                self.history(true);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.weak(if clip {
                "Clip audio"
            } else if Arc::ptr_eq(&self.source, &self.mix) {
                "Source mix"
            } else {
                "Isolated stem"
            });
            crate::theme::checkbox(ui, &mut self.looping, "Loop");
            crate::theme::checkbox(ui, &mut self.spectrum, "Spectrum");
            ui.monospace(format!("{:.2} – {:.2} s", self.region.0, self.region.1));
            if ui.button("Play source").clicked() {
                action = Action::Play(false);
            }
            if ui
                .button("Play notes")
                .on_hover_text("Audition pitches with a reference tone")
                .clicked()
            {
                action = Action::Play(true);
            }
            if ui.button("Stop").clicked() {
                action = Action::Stop;
            }
            if ui.button("Zoom to region").clicked() {
                self.view = self.region;
                self.fit_pitch();
            }
            if ui.button("Fit all").clicked() {
                self.view = (0., self.duration());
                self.fit_pitch();
            }
        });
        if self.looping
            && matches!(action, Action::None)
            && self
                .preview
                .is_some_and(|(time, (a, b))| now - time >= (b - a).max(0.1))
        {
            action = Action::Play(self.playing_notes);
        }
        let cursor = self
            .preview
            .and_then(|(time, (a, b))| (a + now - time < b).then_some(a + now - time));
        if cursor.is_some() || self.looping && self.preview.is_some() {
            ui.ctx().request_repaint();
        }
        self.waveform(ui, locked, cursor);
        self.roll(ui, locked, cursor);
        ui.add_enabled_ui(!locked, |ui| self.inspector(ui));
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if self.job.is_some() {
                ui.spinner();
                ui.label("Detecting notes in region…");
                if ui.button("Cancel").clicked() {
                    self.job = None;
                }
            } else if let Some(new) = &self.candidate {
                let count = self.notes.iter()
                    .filter(|n| n.start_secs >= self.region.0 && n.start_secs < self.region.1 && !self.locks.contains(n))
                    .count();
                ui.weak("Click a green note to accept and lock it.");
                if self.additions{ui.label(format!("{} possible missing notes",new.len()));}else{ui.label(format!("Replace {count} onsets with {} detected notes?", new.len()));}
                if ui.button(if self.additions{"Add detected"}else{"Use detected"}).clicked() {
                    self.replace();
                }
                if ui.button("Keep original").clicked() {
                    self.candidate = None;
                    self.fit_pitch();
                }
            } else {
                ui.weak("Onset");
                ui.add(crate::theme::ValueSlider::new(&mut self.threshold, 0.05..=0.95).fixed_decimals(2));
                let hint = "Reanalyze the displayed audio. Locked notes and notes starting outside the region stay unchanged.";
                if ui.button("Regenerate region").on_hover_text(hint).clicked() {
                    self.regenerate(false);
                }
                if ui.button("Find missing").on_hover_text("Check a wider window at lower onset threshold. Preview additions without replacing existing notes.").clicked(){
                    self.regenerate(true);
                }
                if ui.button("Clean region").on_hover_text("Merge duplicate onsets and weak short fragments. Locks are protected. Undo to restore.").clicked(){
                    self.clean_region();
                }
                ui.weak("Drag waveform to select up to 30 s");
            }
        });
        if let Some(message) = &self.message {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !locked && (!clip || !self.notes.is_empty()),
                    theme::Button::primary(if clip {
                        "Add MIDI track"
                    } else {
                        "Apply corrections"
                    }),
                )
                .clicked()
            {
                action = Action::Accept;
            }
            if ui
                .button(if clip {
                    "Discard"
                } else {
                    "Back without changes"
                })
                .clicked()
            {
                action = Action::Discard;
            }
            ui.weak("Drag to move · drag right edge to resize · double-click to add");
        });
        action
    }
    fn waveform(&mut self, ui: &mut egui::Ui, locked: bool, cursor: Option<f64>) {
        let (mut rect, r) =
            ui.allocate_exact_size(vec2(ui.available_width(), 76.), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 5., palette::bg0());
        rect.min.x += 28.;
        let view = self.view;
        let time = |x: f32| {
            view.0 + ((x - rect.left()) / rect.width()).clamp(0., 1.) as f64 * (view.1 - view.0)
        };
        let x = |t: f64| rect.left() + ((t - view.0) / (view.1 - view.0)) as f32 * rect.width();
        if !locked && let Some(pos) = r.interact_pointer_pos() {
            if r.drag_started() {
                self.anchor = Some(time(pos.x - r.total_drag_delta().unwrap_or_default().x));
            }
            if r.dragged()
                && let Some(a) = self.anchor
            {
                let b = time(pos.x).clamp(a - 30., a + 30.);
                if (a - b).abs() >= 0.05 {
                    self.region = (a.min(b), a.max(b));
                }
            }
            if r.clicked() {
                let span = (self.region.1 - self.region.0).min(view.1 - view.0);
                let a = time(pos.x).min(view.1 - span).max(view.0);
                self.region = (a, a + span);
            }
        }
        let selected = Rect::from_x_y_ranges(x(self.region.0)..=x(self.region.1), rect.y_range());
        painter.rect_filled(selected, 0., role::accent().gamma_multiply(0.16));
        let center = rect.center().y + 7.;
        for col in 0..rect.width().ceil() as usize {
            let px = rect.left() + col as f32;
            let bin = |x| (time(x) * self.source.rate as f64 / 128.) as usize;
            let a = bin(px);
            let b = bin(px + 1.).max(a + 1).min(self.source.peaks.len());
            let amp = self
                .source
                .peaks
                .get(a..b)
                .unwrap_or_default()
                .iter()
                .copied()
                .fold(0f32, f32::max);
            let h = (amp.sqrt() * 26.).clamp(0.5, 26.);
            let color = if selected.x_range().contains(px) {
                role::accent()
            } else {
                palette::text_faint()
            };
            painter.vline(px, center - h..=center + h, (1., color));
        }
        for i in 0..=5 {
            let t = view.0 + (view.1 - view.0) * i as f64 / 5.;
            painter.text(
                pos2(x(t), rect.top() + 2.),
                if i == 5 {
                    egui::Align2::RIGHT_TOP
                } else {
                    egui::Align2::LEFT_TOP
                },
                format!("{t:.2}s"),
                egui::FontId::monospace(10.5),
                palette::text_muted(),
            );
        }
        if let Some(t) = cursor {
            painter.vline(x(t), rect.y_range(), (2., role::PLAYHEAD));
        }
    }

    fn roll(&mut self, ui: &mut egui::Ui, locked: bool, cursor: Option<f64>) {
        let height = (ui.ctx().content_rect().height() - 380.).clamp(136., 350.);
        let (full, r) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
        let painter = ui.painter_at(full);
        let mut rect = full;
        rect.min.x += 28.;
        let view = self.view;
        let span = view.1 - view.0;
        let x = |t: f64| rect.left() + ((t - view.0) / span) as f32 * rect.width();
        let high = self.high;
        let row = height / f32::from(high - self.low + 1);
        for pitch in self.low..=high {
            let y = rect.top() + f32::from(high - pitch) * row;
            let bg = if matches!(pitch % 12, 1 | 3 | 6 | 8 | 10) {
                palette::bg0()
            } else {
                palette::bg1()
            };
            painter.rect_filled(
                Rect::from_min_size(pos2(full.left(), y), vec2(full.width(), row)),
                0.,
                bg,
            );
            if pitch % 12 == 0 {
                painter.text(
                    pos2(full.left() + 3., y),
                    egui::Align2::LEFT_TOP,
                    format!("C{}", pitch as i16 / 12 - 1),
                    egui::FontId::monospace(10.5),
                    palette::text_faint(),
                );
            }
        }
        let painter = ui.painter_at(rect);
        if self.spectrum {
            self.paint_spectrum(&painter, rect, row);
        }
        painter.rect_filled(
            Rect::from_x_y_ranges(x(self.region.0)..=x(self.region.1), rect.y_range()),
            0.,
            role::accent().gamma_multiply(0.07),
        );
        for i in 1..5 {
            painter.vline(
                rect.left() + rect.width() * i as f32 / 5.,
                rect.y_range(),
                (1., palette::BORDER_STRONG),
            );
        }
        let pointer = r
            .interact_pointer_pos()
            .or_else(|| r.hover_pos())
            .filter(|p| rect.contains(*p));
        let mut target = None;
        for (i, n) in self.notes.iter().enumerate() {
            if n.end_secs <= view.0 || n.start_secs >= view.1 {
                continue;
            }
            let y = rect.top() + (high as f32 - n.pitch as f32) * row;
            let pad = Rect::from_min_size(
                pos2(x(n.start_secs), y + 0.5),
                vec2(
                    (x(n.end_secs) - x(n.start_secs)).max(4.),
                    (row - 1.).max(2.),
                ),
            );
            let mut color = match n.confidence {
                Some(s) if s < 0.5 => role::SOLO,
                Some(_) => role::accent(),
                None => role::AUTO_PARAM,
            };
            if self.candidate.is_some()
                && !self.additions
                && !self.locks.contains(n)
                && n.start_secs >= self.region.0
                && n.start_secs < self.region.1
            {
                color = color.gamma_multiply(0.25);
            }
            painter.rect_filled(pad, 2., color);
            if self.locks.contains(n) {
                painter.hline(pad.x_range(), pad.top(), (2., role::SOLO));
            }
            if Some(i) == self.selected {
                painter.rect_stroke(
                    pad,
                    2.,
                    (2., theme::palette::HIGHLIGHT),
                    egui::StrokeKind::Outside,
                );
            }
            if let Some(pos) = pointer
                && pad.contains(pos)
            {
                target = Some((i, pad.right() - pos.x < 5. && pad.width() > 9.));
            }
        }
        let mut accept = None;
        if let Some(notes) = &self.candidate {
            for (idx, n) in notes.iter().enumerate() {
                let y = rect.top() + (high as f32 - n.pitch as f32) * row;
                if r.clicked()
                    && pointer.is_some_and(|p| {
                        p.x >= x(n.start_secs)
                            && p.x <= x(n.end_secs).max(x(n.start_secs) + 3.)
                            && p.y >= y
                            && p.y < y + row
                    })
                {
                    accept = Some(idx);
                }
                painter.rect_filled(
                    Rect::from_min_size(
                        pos2(x(n.start_secs), y),
                        vec2((x(n.end_secs) - x(n.start_secs)).max(3.), row.max(2.)),
                    ),
                    2.,
                    role::PLAY,
                );
            }
        }
        if let Some(t) = cursor {
            painter.vline(x(t), rect.y_range(), (2., role::PLAYHEAD));
        }
        if let Some(i) = accept {
            self.accept_one(i);
        }
        if locked {
            return;
        }
        if r.double_clicked()
            && target.is_none()
            && let Some(pos) = pointer
        {
            let start_secs = (view.0 + span * f64::from((pos.x - rect.left()) / rect.width()))
                .clamp(0., (self.duration() - 0.01).max(0.));
            let pitch = high.saturating_sub(((pos.y - rect.top()) / row) as u8);
            self.checkpoint();
            self.selected = Some(self.notes.len());
            self.notes.push(Note {
                start_secs,
                end_secs: (start_secs + 0.25).min(self.duration()),
                pitch,
                velocity: 96,
                confidence: None,
                pitch_bend: None,
            });
        } else if r.clicked() {
            self.selected = target.map(|t| t.0);
        }
        if r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
            self.drag = target
                .filter(|(i, _)| !self.locks.contains(&self.notes[*i]))
                .map(|(idx, resize)| (idx, self.notes[idx], resize));
        }
        if r.drag_started()
            && let Some((i, _, _)) = self.drag
        {
            self.checkpoint();
            self.selected = Some(i);
        }
        if r.dragged()
            && let Some((idx, mut n, resize)) = self.drag
            && let Some(delta) = r.total_drag_delta()
        {
            let dt = span * f64::from(delta.x / rect.width());
            if resize {
                n.end_secs = (n.end_secs + dt)
                    .clamp((n.start_secs + 0.01).min(self.duration()), self.duration());
            } else {
                let length = n.duration_secs();
                n.start_secs = (n.start_secs + dt).clamp(0., (self.duration() - length).max(0.));
                n.end_secs = n.start_secs + length;
                n.pitch = (n.pitch as f32 - (delta.y / row).round())
                    .clamp(self.low as f32, high as f32) as u8;
            }
            n.confidence = None;
            self.move_curve(self.notes[idx], Some(n));
            self.notes[idx] = n;
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.drag = None;
        }
    }

    fn paint_spectrum(&mut self, painter: &egui::Painter, rect: Rect, row: f32) {
        const COLS: usize = 144;
        const SIZE: usize = 4096;
        if self
            .heat
            .as_ref()
            .is_none_or(|(span, _)| *span != self.view)
        {
            self.heat = Some((self.view, Vec::with_capacity(COLS)));
        }
        let (view, columns) = self.heat.as_mut().unwrap();
        let rate = self.source.rate as f64;
        // Bound the work per repaint and cache the visible window only.
        for col in columns.len()..(columns.len() + 4).min(COLS) {
            let time = view.0 + (view.1 - view.0) * (col as f64 + 0.5) / COLS as f64;
            let center = (time * rate) as usize;
            let mut window = [0f32; SIZE];
            for (i, v) in window.iter_mut().enumerate() {
                if let Some(s) = (center + i)
                    .checked_sub(SIZE / 2)
                    .and_then(|j| self.source.samples.get(j))
                {
                    *v = *s * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SIZE as f32).cos());
                }
            }
            let mut bins = [0f32; SIZE / 2];
            daw_engine::fft::fft_magnitudes(&window, &mut bins);
            let peak = bins.iter().copied().fold(0.001, f32::max);
            columns.push(
                (0..128)
                    .map(|p| {
                        let bin = (440. * 2f64.powf((p as f64 - 69.) / 12.) * SIZE as f64 / rate)
                            .round() as usize;
                        bins.get(bin).copied().unwrap_or_default() / peak
                    })
                    .collect(),
            );
        }
        if columns.len() < COLS {
            painter.ctx().request_repaint();
        }
        let width = rect.width() / COLS as f32;
        for (i, column) in columns.iter().enumerate() {
            for p in self.low..=self.high {
                let level = column[p as usize];
                if level > 0.04 {
                    painter.rect_filled(
                        Rect::from_min_size(
                            pos2(
                                rect.left() + i as f32 * width,
                                rect.top() + f32::from(self.high - p) * row,
                            ),
                            vec2(width, row),
                        ),
                        0.,
                        role::accent().gamma_multiply(0.46 * level.sqrt()),
                    );
                }
            }
        }
    }

    fn inspector(&mut self, ui: &mut egui::Ui) {
        let dragging = ui.input(|i| i.pointer.primary_down());
        self.inspector_drag &= dragging;
        ui.horizontal_wrapped(|ui| {
            let Some(i) = self.selected else {
                ui.weak("Select a note");
                ui.colored_label(role::SOLO, "Low confidence");
                ui.colored_label(role::accent(), "Detected");
                ui.colored_label(role::AUTO_PARAM, "Edited or unscored");
                return;
            };
            let mut n = self.notes[i];
            let mut protect = self.locks.contains(&n);
            if crate::theme::checkbox(ui, &mut protect, "Lock").changed() {
                self.checkpoint();
                if protect {
                    self.locks.push(n);
                } else {
                    self.locks.retain(|l| *l != n);
                }
            }
            if protect {
                return;
            }
            let confidence = n.confidence.map_or_else(
                || "Unscored".into(),
                |s| format!("Confidence {:.0}%", s * 100.),
            );
            ui.colored_label(
                if n.confidence.is_some_and(|s| s < 0.5) {
                    role::SOLO
                } else {
                    role::accent()
                },
                confidence,
            )
            .on_hover_text("Detector strength, not a calibrated probability");
            ui.weak("Pitch");
            ui.add(crate::theme::boxed(
                egui::DragValue::new(&mut n.pitch).range(0..=127),
            ));
            ui.weak("Velocity");
            ui.add(crate::theme::boxed(
                egui::DragValue::new(&mut n.velocity).range(1..=127),
            ));
            ui.weak("Start");
            ui.add(crate::theme::boxed(
                egui::DragValue::new(&mut n.start_secs)
                    .speed(0.01)
                    .range(0.0..=(n.end_secs - 0.001).max(0.))
                    .suffix(" s"),
            ));
            ui.weak("End");
            ui.add(crate::theme::boxed(
                egui::DragValue::new(&mut n.end_secs)
                    .speed(0.01)
                    .range((n.start_secs + 0.001).min(self.duration())..=self.duration())
                    .suffix(" s"),
            ));
            if ui.button("Delete").clicked() {
                self.checkpoint();
                self.move_curve(n, None);
                self.notes.remove(i);
                self.selected = None;
            } else if n != self.notes[i] {
                if !self.inspector_drag {
                    self.checkpoint();
                }
                self.inspector_drag = dragging;
                n.confidence = None;
                self.low = self.low.min(n.pitch);
                self.high = self.high.max(n.pitch);
                self.move_curve(self.notes[i], Some(n));
                self.notes[i] = n;
            }
        });
    }
}

pub(super) struct ClipTarget {
    track: u64,
    clip: daw_core::AudioClip,
    tempo: daw_core::TempoMap,
    generation: u64,
}

impl DawApp {
    pub(crate) fn transcribe_clip(&mut self, kind: MidiStemKind, now: f64) {
        if self.audio_to_midi.is_running() || self.audio_to_midi.review.is_some() {
            self.audio_to_midi.open = true;
            return;
        }
        let (Some(track), Some(crate::SelectedClip::Audio(cid))) =
            (self.selected_track_id, self.selected_clip)
        else {
            return;
        };
        let Some(clip) = self.project.audio_clip(track, cid).cloned() else {
            return;
        };
        let Some(source) = self
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .cloned()
        else {
            self.set_status("The clip is missing or still loading", true, now);
            return;
        };
        let tempo = self.project.tempo_map();
        let target = ClipTarget {
            track,
            clip: clip.clone(),
            tempo: tempo.clone(),
            generation: self.doc.generation,
        };
        let (tx, progress) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("overdaw-clip-transcription".into())
            .spawn(move || {
                let result =
                    daw_transcribe::review::analyze_clip(&clip, &tempo, &source, kind, &flag);
                let _ = tx.send(match result {
                    Ok(r) => PipelineProgress::Ready(Box::new(r)),
                    Err(e) => PipelineProgress::Error(e.to_string()),
                });
            })
        {
            self.set_status(e.to_string(), true, now);
            return;
        }
        let panel = &mut self.audio_to_midi;
        panel.job = Some(AudioToMidiJob {
            progress,
            cancel,
            cancel_requested: false,
            project_generation: self.doc.generation,
            staging: None,
        });
        panel.clip = Some(target);
        panel.open = true;
        panel.error = None;
        panel.stage = "Transcribing clip…".into();
    }

    fn commit_clip_notes(&mut self, notes: &[Note], now: f64) -> Result<(), String> {
        let panel = &self.audio_to_midi;
        let target = panel.clip.as_ref().ok_or("No source clip")?;
        let clip = &target.clip;
        if target.generation != self.doc.generation
            || self.project.audio_clip(target.track, clip.id) != Some(clip)
            || self.project.tempo_map() != target.tempo
        {
            return Err(
                "The source clip or tempo changed. Discard this take and analyze again.".into(),
            );
        }
        if self.recording.session.is_some() || self.edits.dragging() {
            return Err("Finish recording or editing first.".into());
        }
        if self.project.tracks.len() >= daw_core::MAX_TRACKS {
            return Err("No free track slots.".into());
        }
        let stem = &panel.review.as_ref().unwrap().result.stems[0];
        let role = stem.role;
        let profile = stem.profile;
        let name = format!("{} MIDI", clip.name);
        let (start, length) = (clip.start_tick, clip.length_ticks.max(1));
        let tempo = target.tempo.clone();
        let base = tempo.tick_to_seconds(start);
        let tick = |s: f64| tempo.seconds_to_tick(base + s).saturating_sub(start);
        self.edit(crate::edit::Sync::TRACKS, |app| {
            let tid = app.project.add_track(name.clone()).unwrap();
            let t = app.project.track_mut(tid).unwrap();
            daw_transcribe::configure_track_for_role(t, role, &profile, -16., false);
            let cid = app.project.add_clip(tid, name, start, length).unwrap();
            for n in notes {
                let a = tick(n.start_secs).min(length - 1);
                let b = tick(n.end_secs).min(length).max(a + 1);
                app.project
                    .add_note(tid, cid, n.pitch, n.velocity, a, b - a);
            }
            app.project.normalize_plugin_refs();
            app.selected_track_id = Some(tid);
            app.selected_clip = Some(crate::SelectedClip::Midi(cid));
        });
        if self.edits.last_edit_rejected() {
            return Err("The MIDI exceeds the project event budget.".into());
        }
        self.bottom_tab = crate::BottomTab::PianoRoll;
        self.focus.editor = crate::EditorFocus::PianoRoll;
        self.set_status(
            format!("Added {} MIDI notes at the source clip", notes.len()),
            false,
            now,
        );
        Ok(())
    }

    pub(super) fn draw_correction(&mut self, ctx: &egui::Context, now: f64) {
        let panel = &mut self.audio_to_midi;
        let mut editor = panel.correction.take().unwrap();
        let clip = panel.clip.is_some();
        let stem = &panel.review.as_ref().unwrap().result.stems[editor.index];
        let mut action = Action::None;
        let id = egui::Id::unique("note_correction");
        let modal = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).default_height(ctx.content_rect().height()))
            .show(ctx, |ui| {
                ui.set_max_height((ctx.content_rect().height() - 48.).max(180.));
                ui.set_width((ctx.content_rect().width() - 64.).clamp(320., 1050.));
                egui::ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 64.).max(180.))
                    .show(ui, |ui| {
                        action = editor.ui(ui, &stem.name, clip, now);
                    });
            });
        if self
            .focus
            .modal_should_close(&modal, crate::modal_focus::Modal::AudioImport)
        {
            action = Action::Discard;
        }
        if !matches!(action, Action::None) && editor.preview.take().is_some() {
            self.send_command(daw_core::Command::PreviewAudio(None));
        }
        match action {
            Action::Play(_) if self.audio.engine.is_none() => {
                editor.message = Some("Choose an audio output in Audio & MIDI to audition.".into());
            }
            Action::Play(tones) => {
                editor.message = None;
                self.stop_sample_preview();
                self.send_command(daw_core::Command::PreviewAudio(Some(Arc::new(
                    editor.audition(tones),
                ))));
                editor.playing_notes = tones;
                editor.preview = Some((now, editor.region));
            }
            Action::Accept => {
                if !clip && !editor.history_trimmed && editor.past.is_empty() {
                    return;
                }
                editor
                    .notes
                    .sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
                if clip {
                    match self.commit_clip_notes(&editor.notes, now) {
                        Ok(()) => {
                            self.audio_to_midi.abandon();
                            return;
                        }
                        Err(err) => editor.message = Some(err),
                    }
                } else {
                    let review = self.audio_to_midi.review.as_mut().unwrap();
                    let stem = &mut review.result.stems[editor.index];
                    if stem.notes != editor.notes || stem.control_events != editor.controls {
                        stem.control_events = editor.controls;
                        stem.notes = editor.notes;
                        if let Some(kit) = &mut stem.extracted_drum_kit {
                            kit.update_notes(&stem.notes);
                        }
                        review.enabled[editor.index] = !stem.notes.is_empty();
                    }
                    return;
                }
            }
            Action::Discard => {
                if clip {
                    self.audio_to_midi.abandon();
                }
                return;
            }
            Action::Stop | Action::None => {}
        }
        self.audio_to_midi.correction = Some(editor);
    }
}

impl DawApp {
    pub(crate) fn capture_correction(&mut self) {
        use daw_transcribe::{AudioBuffer, StemProfile, StemTranscription};
        let mut samples = vec![0f32; 22050 * 8];
        let mut notes = vec![];
        for (i, pitch) in [
            60u8, 63, 67, 70, 67, 63, 62, 58, 60, 65, 68, 72, 70, 67, 65, 63,
        ]
        .into_iter()
        .enumerate()
        {
            let start_secs = i as f64 * 0.5 + 0.05;
            let n = Note {
                pitch,
                velocity: 92,
                start_secs,
                end_secs: start_secs + 0.37,
                pitch_bend: None,
                confidence: Some(if i % 5 == 2 { 0.41 } else { 0.89 }),
            };
            notes.push(n);
            for j in 0..8200 {
                let phase = j as f32 / 22050.
                    * std::f32::consts::TAU
                    * 440.
                    * 2f32.powf((pitch as f32 - 69.) / 12.);
                samples[(start_secs * 22050.) as usize + j] =
                    phase.sin() * 0.7 * (-(j as f32) / 3200.).exp();
            }
        }
        let source = SourceAudio::from_mix(
            &AudioBuffer::new(22050, vec![samples]),
            &AtomicBool::new(false),
        )
        .unwrap();
        let profile = StemProfile::default();
        let role = InstrumentRole::classify(MidiStemKind::Piano, &profile);
        let stem = StemTranscription {
            kind: MidiStemKind::Piano,
            name: "Electric piano".into(),
            role,
            gm_program: 4,
            is_drum: false,
            notes,
            profile,
            control_events: vec![],
            audio_stem_path: None,
            extracted_drum_kit: None,
        };
        let result = ImportResult {
            source_audio: Some(Arc::new(source)),
            title: "Studio take".into(),
            bpm: Some(120.),
            beat_phase_secs: 0.,
            duration_secs: 8.,
            stems: vec![stem],
            separator_label: "Demo".into(),
            transcriber_label: "Demo".into(),
            detected_key: None,
            tempo_points: vec![],
            warnings: vec![],
        };
        self.audio_to_midi.correction = Editor::new(&result, 0);
        self.audio_to_midi.review = Some(PendingReview {
            result,
            choices: vec![InstrumentChoice::BuiltIn(role)],
            enabled: vec![true],
            _staging: None,
        });
        self.audio_to_midi.open = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correction_prefers_isolated_audio_over_the_mix() {
        let mut app = DawApp::new();
        app.capture_correction();
        let mut result = app.audio_to_midi.review.as_ref().unwrap().result.clone();
        let kind = result.stems[0].kind;
        let cancel = AtomicBool::new(false);
        let mut mix = SourceAudio::from_mix(
            &daw_transcribe::AudioBuffer::new(22050, vec![vec![0.; 22050]]),
            &cancel,
        )
        .unwrap();
        let original = result.source_audio.take().unwrap();
        mix.stems.insert(kind, original.clone());
        result.source_audio = Some(Arc::new(mix));
        let editor = Editor::new(&result, 0).unwrap();
        assert!(Arc::ptr_eq(&original, &editor.source));
    }

    #[test]
    fn bend_curve_follows_edit_and_undo() {
        let mut app = DawApp::new();
        app.capture_correction();
        let e = app.audio_to_midi.correction.as_mut().unwrap();
        let n = e.notes[0];
        let bend = daw_core::MidiControlKind::PitchBend;
        e.controls = vec![(n.start_secs, bend, 500), (n.end_secs, bend, 0)];
        e.checkpoint();
        e.move_curve(
            n,
            Some(Note {
                start_secs: 5.,
                end_secs: 6.,
                ..n
            }),
        );
        assert_eq!(e.controls, vec![(5., bend, 500), (6., bend, 0)]);
        e.history(false);
        assert_eq!(e.controls[1].0, n.end_secs);
    }

    #[test]
    fn missing_review_rejects_duplicates_and_restores_bends_on_redo() {
        let mut app = DawApp::new();
        app.capture_correction();
        let e = app.audio_to_midi.correction.as_mut().unwrap();
        let missing = e.notes.remove(1);
        e.region = (0., 1.);
        e.locks.push(e.notes[0]);
        e.additions = true;
        let (tx, rx) = std::sync::mpsc::channel();
        let bend = daw_core::MidiControlKind::PitchBend;
        let curve = vec![
            (missing.start_secs + 0.1, bend, 512),
            (missing.end_secs, bend, 0),
        ];
        tx.send(Ok(daw_transcribe::MelodicOutput {
            notes: vec![e.notes[0], missing, e.notes[1]],
            control_events: curve.clone(),
            warning: None,
        }))
        .unwrap();
        e.job = Some(Detection {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        e.poll(&egui::Context::default());
        assert_eq!(e.candidate.as_deref(), Some([missing].as_slice()));
        e.replace();
        assert!(e.notes.contains(&missing));
        assert!(e.notes.contains(&e.locks[0]));
        assert_eq!(e.controls, curve);
        e.history(false);
        assert!(e.controls.is_empty());
        e.history(true);
        assert_eq!(e.controls, curve);
    }
    #[test]
    fn additions_and_cleanup_are_reversible() {
        let mut app = DawApp::new();
        app.capture_correction();
        let e = app.audio_to_midi.correction.as_mut().unwrap();
        let original = e.notes.clone();
        e.region = (0., e.duration());
        let mut extra = original[0];
        extra.pitch = 100;
        e.additions = true;
        e.candidate = Some(vec![extra]);
        e.replace();
        assert_eq!(e.notes.len(), original.len() + 1);
        e.history(false);
        assert_eq!(e.notes, original);
        e.locks.push(original[0]);
        e.notes.extend([extra, extra]);
        e.clean_region();
        assert_eq!(e.notes.len(), original.len() + 1);
        assert!(e.notes.contains(&original[0]));
        e.history(false);
        assert_eq!(e.notes.len(), original.len() + 2);
    }
    #[test]
    fn accepted_suggestion_survives_bulk_replace_and_undo() {
        let mut app = DawApp::new();
        app.capture_correction();
        let editor = app.audio_to_midi.correction.as_mut().unwrap();
        let before = editor.notes.clone();
        let mut suggestion = before[0];
        suggestion.velocity = 17;
        editor.region = (0., editor.duration());
        editor.candidate = Some(vec![suggestion]);
        editor.accept_one(0);
        editor.replace();
        assert_eq!(editor.notes, vec![suggestion]);
        editor.history(false);
        editor.history(false);
        assert_eq!(editor.notes, before);
        assert!(editor.locks.is_empty());
    }

    #[test]
    fn candidate_preview_and_replacement_use_half_open_onsets() {
        let mut app = DawApp::new();
        app.capture_correction();
        let e = app.audio_to_midi.correction.as_mut().unwrap();
        let before = e.notes.clone();
        e.region = (before[1].start_secs, before[3].start_secs);
        assert_eq!(e.audition(false).left_slice().len(), 22050);
        assert!(e.audition(true).left_slice().iter().any(|x| *x != 0.));
        e.candidate = Some(vec![]);
        assert!(e.audition(true).left_slice().iter().all(|x| *x == 0.));
        assert_eq!(e.notes, before);
        e.replace();
        let mut expected = before.clone();
        expected.drain(1..3);
        assert_eq!(e.notes, expected);
        e.history(false);
        assert_eq!(e.notes, before);
        e.history(true);
        assert_eq!(e.notes, expected);
        assert_eq!(
            app.audio_to_midi.review.as_ref().unwrap().result.stems[0].notes,
            before
        );
    }

    fn click(app: &mut DawApp, ctx: &egui::Context, label: &str) {
        let mut frame = eframe::Frame::_new_kittest();
        let mut draw = |events| {
            let raw = egui::RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(840., 580.))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| eframe::App::ui(app, ui, &mut frame));
            out.textures_delta.clear();
            out.shapes
        };
        draw(vec![]);
        let pos = draw(vec![])
            .iter()
            .rev()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {label}"));
        assert!(pos.y < 580.);
        for pressed in [true, false] {
            draw(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
    }

    #[test]
    fn compact_review_discards_or_stages_without_project_edits() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.capture_correction();
        let history = app.edits.undo_len();
        for (button, count) in [("Back without changes", 16), ("Apply corrections", 15)] {
            if app.audio_to_midi.correction.is_none() {
                click(&mut app, &ctx, "Edit notes");
            }
            click(&mut app, &ctx, "Delete");
            assert_eq!(
                app.audio_to_midi.correction.as_ref().unwrap().notes.len(),
                15
            );
            click(&mut app, &ctx, button);
            assert!(app.audio_to_midi.correction.is_none());
            assert_eq!(
                app.audio_to_midi.review.as_ref().unwrap().result.stems[0]
                    .notes
                    .len(),
                count
            );
            assert_eq!(app.edits.undo_len(), history);
        }
    }

    #[test]
    fn clip_worker_stages_then_commits_at_source_position_in_one_undo() {
        let mut app = DawApp::new();
        let track = app.project.tracks[0].id;
        let cid = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 3840, 1920)
            .unwrap();
        let data: Vec<_> = (0..22050)
            .map(|i| (std::f32::consts::TAU * 440. * i as f32 / 22050.).sin() * 0.6)
            .collect();
        app.audio_cache.insert(
            "take.wav",
            Arc::new(daw_core::DecodedAudio::from_channels(
                22050,
                data.clone(),
                data,
                vec![],
            )),
        );
        app.selected_track_id = Some(track);
        app.selected_clip = Some(crate::SelectedClip::Audio(cid));
        let original = app.project.audio_clip(track, cid).unwrap().clone();
        let tracks = app.project.tracks.len();
        let history = app.edits.undo_len();
        app.transcribe_clip(MidiStemKind::Piano, 0.);
        for _ in 0..600 {
            app.poll_audio_to_midi(0.1);
            if !app.audio_to_midi.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let notes = app.audio_to_midi.correction.as_ref().unwrap().notes.clone();
        assert!(!notes.is_empty());
        app.project.transport.bpm = 90.;
        assert!(app.commit_clip_notes(&notes, 0.).is_err());
        app.project.transport.bpm = 120.;
        app.project.audio_clip_mut(track, cid).unwrap().offset_secs = 0.2;
        assert!(app.commit_clip_notes(&notes, 0.).is_err());
        app.project.audio_clip_mut(track, cid).unwrap().offset_secs = original.offset_secs;
        assert_eq!(app.project.tracks.len(), tracks);
        assert_eq!(app.edits.undo_len(), history);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        click(&mut app, &ctx, "Add MIDI track");
        assert!(app.audio_to_midi.review.is_none());
        assert_eq!(app.project.tracks.len(), tracks + 1);
        let crate::SelectedClip::Midi(mid) = app.selected_clip.unwrap() else {
            panic!()
        };
        let clip = app
            .project
            .clip(app.selected_track_id.unwrap(), mid)
            .unwrap();
        assert_eq!((clip.start_tick, clip.length_ticks), (3840, 1920));
        assert_eq!(clip.notes.len(), notes.len());
        assert_eq!(app.project.audio_clip(track, cid), Some(&original));
        assert_eq!(app.edits.undo_len(), history + 1);
        app.perform_undo(0.);
        assert_eq!(app.project.tracks.len(), tracks);
        assert_eq!(app.project.audio_clip(track, cid), Some(&original));
    }
}
