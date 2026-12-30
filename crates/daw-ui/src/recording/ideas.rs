//! Idea History: the phrases you played before the last one, to hear again
//! and add to the song. Nothing here is saved with the project.
use super::phrase_buffer::Idea;
use super::retro::pair_parts;
use super::*;
use crate::theme::{self, Button, Icon, Kind, palette};
use daw_core::{Command, MidiControlKind, monotonic_ns};

const ROW: f32 = 40.0;
const SUSTAIN: MidiControlKind = MidiControlKind::ControlChange(64);

/// One note of an idea in microseconds from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tone {
    at: u64,
    end: u64,
    track: u64,
    pitch: u8,
    velocity: u8,
}

struct Playback {
    idea: u64,
    started_ns: u64,
    /// Not yet sounding, earliest last.
    waiting: Vec<Tone>,
    sounding: Vec<Tone>,
}

#[derive(Default)]
pub(crate) struct IdeaPanel {
    pub(crate) open: bool,
    playback: Option<Playback>,
}

/// The notes of `idea` on their instruments. The live engine takes no
/// controllers from here, so a held sustain pedal lengthens the notes.
fn tones(idea: &Idea, fallback: Option<u64>) -> Vec<Tone> {
    let start = idea
        .events
        .iter()
        .find(|e| matches!(e.event, LiveMidiEvent::NoteOn { .. }))
        .map_or(0, |e| e.at_ns);
    let parts = pair_parts(
        &idea.events,
        |e| e.at_ns.saturating_sub(start) / 1_000,
        fallback,
    );
    let mut out = Vec::new();
    for (track, part) in parts {
        let Some(track) = track else { continue };
        for n in part.notes {
            let mut end = n.start_tick + n.duration_ticks;
            let pedal = |v: &&MidiControlPoint| v.kind == SUSTAIN && v.channel == n.channel;
            let down = part
                .controls
                .iter()
                .filter(pedal)
                .rfind(|v| v.tick <= end)
                .is_some_and(|v| v.value >= 64);
            if down {
                end = part
                    .controls
                    .iter()
                    .filter(pedal)
                    .find(|v| v.tick > end && v.value < 64)
                    .map_or(end, |v| v.tick);
            }
            out.push(Tone {
                at: n.start_tick,
                end,
                track,
                pitch: n.pitch,
                velocity: n.velocity,
            });
        }
    }
    out.sort_by_key(|t| std::cmp::Reverse((t.at, t.pitch)));
    out
}

fn ago(ns: u64) -> String {
    match ns / 1_000_000_000 {
        0..5 => "just now".into(),
        s @ 5..60 => format!("{s} s ago"),
        s => format!("{} min ago", s / 60),
    }
}

impl DawApp {
    pub(crate) fn toggle_ideas(&mut self) {
        self.ideas.open = !self.ideas.open;
        if !self.ideas.open {
            self.stop_idea();
        }
    }

    pub(crate) fn stop_idea(&mut self) {
        if let Some(playback) = self.ideas.playback.take() {
            for t in playback.sounding {
                self.send_command(Command::NoteOff {
                    track_id: t.track,
                    pitch: t.pitch,
                });
            }
        }
    }

    fn play_idea(&mut self, idea: &Idea) {
        self.stop_idea();
        let waiting = tones(idea, self.capture_fallback())
            .into_iter()
            .filter(|t| self.project.track(t.track).is_some())
            .collect();
        self.ideas.playback = Some(Playback {
            idea: idea.id,
            started_ns: monotonic_ns(),
            waiting,
            sounding: Vec::new(),
        });
    }

    /// Sends the notes that are due by `now_ns`. Runs once per frame.
    fn advance_idea(&mut self, now_ns: u64) -> Option<std::time::Duration> {
        if self.recording.session.is_some() {
            self.stop_idea();
        }
        let playback = self.ideas.playback.as_mut()?;
        let now = now_ns.saturating_sub(playback.started_ns) / 1_000;
        let mut commands = Vec::new();
        let off = |t: &Tone| Command::NoteOff {
            track_id: t.track,
            pitch: t.pitch,
        };
        playback.sounding.retain(|t| {
            if t.end <= now {
                commands.push(off(t));
            }
            t.end > now
        });
        while playback.waiting.last().is_some_and(|t| t.at <= now) {
            let Some(t) = playback.waiting.pop() else {
                break;
            };
            // The same key again: let go first, as on a keyboard.
            playback.sounding.retain(|old| {
                let same = (old.track, old.pitch) == (t.track, t.pitch);
                if same {
                    commands.push(off(old));
                }
                !same
            });
            commands.push(Command::NoteOn {
                track_id: t.track,
                pitch: t.pitch,
                velocity: t.velocity,
            });
            playback.sounding.push(t);
        }
        let next = playback
            .sounding
            .iter()
            .map(|t| t.end)
            .chain(playback.waiting.last().map(|t| t.at))
            .min();
        if next.is_none() {
            self.ideas.playback = None;
        }
        for command in commands {
            self.send_command(command);
        }
        next.map(|at| std::time::Duration::from_micros(at.saturating_sub(now)))
    }

    pub(crate) fn draw_ideas_window(&mut self, ctx: &egui::Context, ui_time: f64) {
        if let Some(wait) = self.advance_idea(monotonic_ns()) {
            ctx.request_repaint_after(wait);
        }
        if !self.ideas.open {
            return;
        }
        let ideas = self.retro.all_ideas();
        let now = monotonic_ns();
        let playing = self.ideas.playback.as_ref().map(|p| p.idea);
        let mut open = true;
        let (mut play, mut stop, mut add) = (None, false, None);
        let busy = self.recording.session.is_some() || self.recording.is_finalizing();
        let screen = ctx.content_rect();
        let width = (screen.width() - 32.0).clamp(300.0, 460.0);
        egui::Window::new(crate::theme::window_title("Idea History"))
            .id(crate::modal_focus::Window::Ideas.id())
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(width)
            .max_width(width)
            .default_pos(egui::pos2(
                screen.right() - width - 28.0,
                screen.top() + 120.0,
            ))
            .show(ctx, |ui| {
                ui.set_width(width - 24.0);
                if ideas.is_empty() {
                    ui.label("Play a few notes on your keyboard or controller.");
                    theme::caption(ui, "Phrases you play without recording show up here.");
                    return;
                }
                theme::caption(ui, "Kept until you close OverDAW or open another song.");
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .max_height((screen.height() - 260.0).clamp(140.0, 420.0))
                    .show(ui, |ui| {
                        for (index, idea) in ideas.iter().enumerate() {
                            ui.push_id(idea.id, |ui| {
                                ui.horizontal(|ui| {
                                    let on = playing == Some(idea.id);
                                    let name = format!("idea {}", index + 1);
                                    let (icon, verb) = if on {
                                        (Icon::Stop, "Stop")
                                    } else {
                                        (Icon::Play, "Play")
                                    };
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            Button::icon(icon)
                                                .small()
                                                .kind(Kind::Ghost)
                                                .tooltip(format!("{verb} {name}")),
                                        )
                                        .clicked()
                                    {
                                        if on {
                                            stop = true;
                                        } else {
                                            play = Some(idea.clone());
                                        }
                                    }
                                    let info = self.idea_summary(idea, now);
                                    let sketch = (ui.available_width() - 214.0).max(60.0);
                                    paint_idea(ui, idea, sketch, on);
                                    ui.allocate_ui(egui::vec2(132.0, ROW), |ui| {
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            for line in info {
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(line)
                                                            .size(12.0)
                                                            .color(palette::text_muted()),
                                                    )
                                                    .truncate(),
                                                );
                                            }
                                        });
                                    });
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            Button::new("Add").small().tooltip(format!(
                                                "Add {name} at the playhead, on the instrument you played"
                                            )),
                                        )
                                        .clicked()
                                    {
                                        add = Some(idea.id);
                                    }
                                });
                            });
                            ui.add_space(4.0);
                        }
                    });
            });
        if stop {
            self.stop_idea();
        }
        if let Some(idea) = play {
            self.play_idea(&idea);
            ctx.request_repaint();
        }
        if let Some(id) = add {
            self.stop_idea();
            self.recover_idea(id, ui_time);
        }
        if !open {
            self.toggle_ideas();
        }
    }

    /// Two phrases for the `ideas` screenshot.
    pub(crate) fn play_example_ideas(&mut self) {
        let phrases: [(u64, &[u8]); 2] = [
            (0, &[60, 64, 67, 71, 72, 71, 67, 64]),
            (12_000, &[48, 55, 60, 58, 55, 51]),
        ];
        for (start, pitches) in phrases {
            for (i, &pitch) in pitches.iter().enumerate() {
                let at = (start + i as u64 * 300) * 1_000_000;
                self.record_note_on(pitch, 96, at);
                self.record_note_off(pitch, at + 250_000_000);
            }
        }
        self.ideas.open = true;
    }

    fn idea_summary(&self, idea: &Idea, now: u64) -> [String; 2] {
        let tones = tones(idea, self.capture_fallback());
        let mut onsets: Vec<_> = idea
            .events
            .iter()
            .filter(|e| matches!(e.event, LiveMidiEvent::NoteOn { .. }))
            .map(|e| e.at_ns as f64 / 1e9)
            .collect();
        let count = onsets.len();
        onsets.dedup_by(|a, b| *a - *b < 0.03);
        // Played along with the song, the tempo is the song's.
        let free = idea.events.first().is_some_and(|e| e.song_tick.is_none());
        let bpm = (free && onsets.len() >= 6)
            .then(|| daw_transcribe::transcribe::estimate_bpm(&onsets))
            .flatten()
            .map(|bpm| format!(" · ~{bpm:.0} BPM"))
            .unwrap_or_default();
        let mut tracks: Vec<_> = tones.iter().map(|t| t.track).collect();
        tracks.sort_unstable();
        tracks.dedup();
        let on = match tracks.as_slice() {
            [id] => self
                .project
                .track(*id)
                .map_or_else(|| "Track deleted".into(), |t| t.name.clone()),
            [] => "No instrument".into(),
            many => format!("{} tracks", many.len()),
        };
        let when = ago(now.saturating_sub(idea.ended_ns()));
        [format!("{count} notes{bpm}"), format!("{on} · {when}")]
    }
}

/// A small piano roll, so ideas are recognizable without playing them.
fn paint_idea(ui: &mut egui::Ui, idea: &Idea, width: f32, active: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, ROW), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, palette::card());
    // Any track will do: only time and pitch are drawn.
    let mut notes = tones(idea, Some(0));
    notes.sort_unstable_by_key(|t| (t.at, t.pitch, t.track));
    notes.dedup_by_key(|t| (t.at, t.pitch));
    let end = notes.iter().map(|t| t.end).max().unwrap_or(1).max(1) as f32;
    let low = notes.iter().map(|t| t.pitch).min().unwrap_or(60);
    let high = notes.iter().map(|t| t.pitch).max().unwrap_or(60);
    let inner = rect.shrink2(egui::vec2(6.0, 5.0));
    let rows = f32::from((high - low).max(11)) + 1.0;
    let color = if active {
        theme::role::accent()
    } else {
        palette::text_muted()
    };
    for t in notes {
        let x = |at: u64| inner.left() + inner.width() * at as f32 / end;
        let y = inner.bottom() - inner.height() * (f32::from(t.pitch - low) + 0.5) / rows;
        let bar = egui::Rect::from_min_max(
            egui::pos2(x(t.at), y - 1.0),
            egui::pos2(x(t.end).max(x(t.at) + 2.0), y + 1.0),
        );
        painter.rect_filled(bar, 1.0, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn on(pitch: u8) -> LiveMidiEvent {
        LiveMidiEvent::NoteOn {
            pitch,
            velocity: 100,
        }
    }

    fn play(app: &mut DawApp, start_ms: u64, pitches: &[u8]) {
        let tempo = app.project.tempo_map();
        for (i, &pitch) in pitches.iter().enumerate() {
            for (event, at) in [(on(pitch), 0), (LiveMidiEvent::NoteOff { pitch }, 400)] {
                let ns = (start_ms + i as u64 * 500 + at) * MS;
                app.remember_played_midi(event, MidiSource::Local, ns, &tempo, &[]);
            }
        }
    }

    fn app() -> (DawApp, u64) {
        let mut app = DawApp::new();
        app.project = Project::default();
        app.project.transport.bpm = 120.0;
        // Nothing armed, so the keys play the selected instrument.
        for t in &mut app.project.tracks {
            t.armed = false;
        }
        let id = app.project.add_track("Keys").unwrap();
        app.selected_track_id = Some(id);
        (app, id)
    }

    fn pitches(idea: &Idea) -> Vec<u8> {
        idea.events
            .iter()
            .filter_map(|e| match e.event {
                LiveMidiEvent::NoteOn { pitch, .. } => Some(pitch),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn earlier_phrases_survive_later_ones_and_strays_do_not() {
        let (mut app, _) = app();
        play(&mut app, 0, &[60, 62, 64]);
        play(&mut app, 10_000, &[40]); // A stray key.
        play(&mut app, 20_000, &[67, 69, 71, 72]);
        let ideas = app.retro.all_ideas();
        assert_eq!(
            ideas.iter().map(pitches).collect::<Vec<_>>(),
            [vec![67, 69, 71, 72], vec![60, 62, 64]],
            "newest first, including the phrase still in the buffer"
        );
        // Its id does not change when the next phrase finishes it.
        play(&mut app, 40_000, &[50, 52, 53]);
        assert_eq!(app.retro.all_ideas()[1].id, ideas[0].id);
        // The history is bounded and forgets the oldest.
        for i in 0..40 {
            play(&mut app, 60_000 + i * 10_000, &[60, 61, 62]);
        }
        assert_eq!(app.retro.all_ideas().len(), 25);
        app.retro.reset();
        assert!(app.retro.all_ideas().is_empty());
    }

    #[test]
    fn recovering_an_older_idea_is_one_undo_step_and_keeps_the_rest() {
        let (mut app, track) = app();
        play(&mut app, 0, &[60, 62, 64]);
        play(&mut app, 10_000, &[67, 69, 71]);
        let old = app.retro.all_ideas()[1].id;
        app.transport.playhead_tick = 3_840;
        app.recover_idea(old, 0.0);
        let clips = &app.project.track(track).unwrap().clips;
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].start_tick, 3_840);
        let notes: Vec<_> = clips[0]
            .notes
            .iter()
            .map(|n| (n.pitch, n.start_tick, n.duration_ticks))
            .collect();
        // 500 ms at 120 BPM is one beat.
        assert_eq!(notes, [(60, 0, 768), (62, 960, 768), (64, 1_920, 768)]);
        assert_eq!(app.retro.all_ideas().len(), 2, "ideas stay available");
        app.perform_undo(0.0);
        assert!(app.project.track(track).unwrap().clips.is_empty());
        // Capture still means the newest phrase, which stays in the history.
        app.capture_retrospective_midi(0.0);
        let clips = &app.project.track(track).unwrap().clips;
        assert_eq!(clips[0].notes[0].pitch, 67);
        assert_eq!(app.retro.all_ideas().len(), 2);
    }

    #[test]
    fn playback_sends_each_note_once_and_never_leaves_one_hanging() {
        let (mut app, _) = app();
        play(&mut app, 0, &[60, 60, 64]);
        let idea = app.retro.all_ideas()[0].clone();
        app.play_idea(&idea);
        let start = app.ideas.playback.as_ref().unwrap().started_ns;
        let state = |app: &DawApp| {
            app.ideas
                .playback
                .as_ref()
                .map(|p| (p.waiting.len(), p.sounding.len()))
        };
        assert!(app.advance_idea(start).is_some());
        assert_eq!(state(&app), Some((2, 1)));
        // A late frame skips past the end of one note and into the next.
        app.advance_idea(start + 600 * MS);
        assert_eq!(state(&app), Some((1, 1)));
        app.advance_idea(start + 950 * MS);
        assert_eq!(state(&app), Some((1, 0)));
        app.advance_idea(start + 9_000 * MS);
        assert_eq!(state(&app), Some((0, 1)), "a skipped note is heard late");
        assert!(app.advance_idea(start + 9_001 * MS).is_none());
        assert_eq!(state(&app), None);
        // Closing the window silences it.
        app.toggle_ideas();
        app.play_idea(&idea);
        app.toggle_ideas();
        assert_eq!(state(&app), None);
    }

    #[test]
    fn a_held_pedal_lengthens_notes() {
        let (mut app, track) = app();
        let tempo = app.project.tempo_map();
        for (ms, event) in [
            (0, on(60)),
            (100, LiveMidiEvent::ControlChange { cc: 64, value: 127 }),
            (200, LiveMidiEvent::NoteOff { pitch: 60 }),
            (900, LiveMidiEvent::ControlChange { cc: 64, value: 0 }),
            (1_000, on(62)),
            (1_100, LiveMidiEvent::NoteOff { pitch: 62 }),
            (1_200, on(64)),
            (1_300, LiveMidiEvent::NoteOff { pitch: 64 }),
        ] {
            app.remember_played_midi(event, MidiSource::Local, ms * MS, &tempo, &[]);
        }
        let mut heard = tones(&app.retro.all_ideas()[0], Some(track));
        heard.reverse();
        let ends: Vec<_> = heard.iter().map(|t| t.end / 1_000).collect();
        assert_eq!(ends, [900, 1_100, 1_300]);
    }
}
