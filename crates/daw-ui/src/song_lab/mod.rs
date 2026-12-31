//! Opt-in workspace for trying out songwriting edits against real projects.
//! Only UI drafts and analysis stay in this window. All edits go through
//! the normal undo, budget, engine sync and save paths.
mod arrange;
mod panel;
mod record;
#[cfg(test)]
mod tests;
use crate::{DawApp, SelectedClip, edit::Sync};
use daw_core::{Project, model::Harmony};
use daw_transcribe::InstrumentRole as Role;
use record::{Analysis, Input, Scan};
use std::sync::{Arc, mpsc};

type Pair = (u64, u64);
const ROOTS: [&str; 12] = [
    "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
];
fn chord_name((root, minor): (u8, bool)) -> String {
    format!(
        "{}{}",
        ROOTS[usize::from(root) % 12],
        if minor { "m" } else { "" }
    )
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Tab {
    #[default]
    Chords,
    Links,
    Sounds,
    Follow,
    Comps,
    Tempo,
    Pitch,
}

pub(super) struct Lab {
    pub open: bool,
    tab: Tab,
    draft: Harmony,
    last: Option<Harmony>,
    destination: u64,
    source: Option<Pair>,
    role: Role,
    filter: String,
    guide: Option<Pair>,
    kick: bool,
    strength: u8,
    name: String,
    job: Option<mpsc::Receiver<Result<Scan, &'static str>>>,
    scan: Option<Scan>,
    selected: usize,
    shift: i8,
    correction: f32,
    message: Result<&'static str, &'static str>,
}
impl Default for Lab {
    fn default() -> Self {
        Self {
            open: false,
            tab: Tab::Chords,
            draft: blank(),
            last: None,
            destination: 1,
            source: None,
            role: Role::ElectricPiano,
            filter: String::new(),
            guide: None,
            kick: true,
            strength: 85,
            name: String::new(),
            job: None,
            scan: None,
            selected: 0,
            shift: 0,
            correction: 1.,
            message: Ok("Use a project copy for testing. Each applied change supports Undo."),
        }
    }
}
fn blank() -> Harmony {
    Harmony {
        first_bar: 0,
        chords: [(0, false); 4],
        locked: [false; 4],
        parts: [(0, [0; 4]); 2],
    }
}
enum Action {
    Place(Pair, u64),
    Unique(Pair),
    New(Role),
    Swap(u64, Role),
    Follow(arrange::Groove),
    Print(Harmony),
    Detach,
    Save(u64, String),
    Recall(usize, u64),
    Forget(usize),
    Scan(Pair, bool),
    Map,
    Tune,
}
impl Lab {
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else {
            return;
        };
        match job.try_recv() {
            Ok(Ok(scan)) => {
                self.scan = Some(scan);
                self.selected = 0;
                self.shift = 0;
                self.message = Ok("Scan complete. Review the result before applying.");
            }
            Ok(Err(error)) => self.message = Err(error),
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => self.message = Err("Analysis stopped."),
        }
        self.job = None;
    }
}

impl DawApp {
    pub(super) fn draw_song_lab(&mut self, ctx: &egui::Context) {
        if !self.lab.open || self.start_screen_visible() {
            return;
        }
        self.lab.poll(ctx);
        if self.lab.scan.as_ref().is_some_and(|s| {
            !s.input.matches(&self.project)
                || self
                    .audio_cache
                    .get_cached(std::path::Path::new(&s.input.clip.file_path))
                    .is_none_or(|audio| !Arc::ptr_eq(audio, &s.input.source))
        }) {
            self.lab.scan = None;
            self.lab.message = Err("Audio or tempo changed. Scan again.");
        }
        let mut open = true;
        let mut action = None;
        let busy =
            self.recording.timing_locked() || self.edits.dragging() || self.clip_process.is_some();
        egui::Window::new(crate::theme::window_title("Song Lab"))
            .id(crate::modal_focus::Window::SongLab.id())
            .open(&mut open)
            .collapsible(false)
            .default_pos(egui::pos2(
                (ctx.content_rect().right() - 620.).max(10.),
                (ctx.content_rect().bottom() - 600.).clamp(12., 154.),
            ))
            .default_width(580.)
            .default_height(530.)
            .max_height((ctx.content_rect().height() - 100.).max(220.))
            .vscroll(true)
            .show(ctx, |ui| {
                if busy {
                    ui.label("Finish recording, dragging or processing audio before editing.");
                }
                ui.add_enabled_ui(!busy, |ui| {
                    action = self.lab.panel(
                        ui,
                        &self.project,
                        self.selected_track_id,
                        self.selected_clip,
                    );
                });
            });
        self.lab.open = open;
        if !busy && let Some(a) = action {
            self.lab.message = self.lab_action(a);
        }
    }

    fn lab_scan(&mut self, (track, id): Pair, pitch: bool) -> Result<&'static str, &'static str> {
        let clip = self
            .project
            .audio_clip(track, id)
            .ok_or("Select an audio clip.")?;
        if clip.looped
            || clip.follow_tempo
            || !clip.warp_markers.is_empty()
            || clip.has_pitch_shift()
            || !clip.takes.is_empty()
            || !self
                .project
                .track(track)
                .is_some_and(|t| t.accepts_clips() && t.edit_group == 0)
        {
            return Err(
                "Choose plain, unwarped audio on an ungrouped track. Consolidate a copy first if needed.",
            );
        }
        let source = self
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .ok_or("Audio is missing or loading.")?;
        let input = Input {
            track,
            clip: clip.clone(),
            source: Arc::clone(source),
            map: self.project.tempo_map(),
            meter: self.project.transport.time_signature,
        };
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("Song Lab analysis".into())
            .spawn(move || {
                let _ = tx.send(input.scan(pitch));
            })
            .map_err(|_| "Unable to start analysis.")?;
        self.lab.job = Some(rx);
        self.lab.scan = None;
        Ok("Analyzing the selected recording…")
    }

    pub(crate) fn lab_placement(
        &mut self,
        source: Pair,
        bar: Option<u64>,
    ) -> Result<&'static str, &'static str> {
        self.lab_action(match bar {
            Some(bar) => Action::Place(source, bar),
            None => Action::Unique(source),
        })
    }

    fn lab_action(&mut self, a: Action) -> Result<&'static str, &'static str> {
        let sync = match a {
            Action::Scan(pair, pitch) => return self.lab_scan(pair, pitch),
            Action::Place(..) | Action::Unique(..) | Action::Follow(_) => Sync::SEQUENCE,
            Action::Recall(..) | Action::Tune => Sync::AUDIO,
            Action::Save(..) | Action::Forget(_) | Action::Detach => Sync::NONE,
            _ => Sync::TRACKS,
        };
        let result = self.edit(sync, |app| {
            let mut p = app.project.clone();
            let message = match a {
                Action::Place(pair, bar) => {
                    arrange::link(&mut p, pair, bar)?;
                    "Placed a linked clip. Edit notes in either copy."
                }
                Action::Unique((_, c)) => {
                    p.make_independent(c);
                    "This clip now edits independently."
                }
                Action::New(role) => {
                    arrange::new_sound(&mut p, role)?;
                    "Added an instrument track with the full patch."
                }
                Action::Swap(t, role) => {
                    arrange::replace_sound(&mut p, t, role)?;
                    "Changed sound. Existing effects and mixer settings kept."
                }
                Action::Follow(g) => {
                    let changes = arrange::rhythm(&p, g)?;
                    if changes.is_empty() {
                        return Err("No attacks within range need moving.");
                    }
                    p.update_notes(g.target.0, g.target.1, &changes);
                    "Moved matching notes. Use Undo to compare."
                }
                Action::Print(next) => {
                    arrange::print_parts(&mut p, next)?;
                    "Bass and keys are editable MIDI. Lock custom bars before updating."
                }
                Action::Detach => {
                    p.song_lab.harmony = None;
                    "Kept both parts as ordinary MIDI. The lane is free."
                }
                Action::Save(t, name) => {
                    record::save_comp(&mut p, t, &name)?;
                    "Saved the active take choices."
                }
                Action::Recall(i, t) => {
                    record::recall(&mut p, i, t)?;
                    "Restored the take choices."
                }
                Action::Forget(i) => {
                    p.song_lab.comps.remove(i);
                    "Removed the saved choices. Audio is unchanged."
                }
                Action::Map | Action::Tune => {
                    let scan = app.lab.scan.as_ref().ok_or("Scan the recording first.")?;
                    match &scan.result {
                        Analysis::Tempo { bpm, points, .. } => {
                            if app.transport.playing_target(&app.project.transport) {
                                return Err("Stop playback to set project time.");
                            }
                            record::adopt(&mut p, &scan.input, *bpm, points.clone())?;
                            "Tempo mapped. The source plays at its original speed."
                        }
                        Analysis::Pitch(notes) => {
                            let note = *notes.get(app.lab.selected).ok_or("Choose a note.")?;
                            record::tune(
                                &mut p,
                                &scan.input,
                                note,
                                app.lab.shift,
                                app.lab.correction,
                            )?;
                            "Isolated and tuned the note. Use Undo to restore the whole clip."
                        }
                    }
                }
                Action::Scan(..) => unreachable!(),
            };
            app.project = p;
            Ok(message)
        });
        if self.edits.last_edit_rejected() {
            return Err("Edit exceeds project limits.");
        }
        if result.is_ok() && matches!(self.lab.tab, Tab::Pitch | Tab::Tempo) {
            self.lab.scan = None;
        }
        result
    }
}
