//! Clip > Set Tempo from Recording: finds the beats of a take that was
//! played without a click, shows and plays them, and puts the song's bars on
//! them once they look and sound right.
//!
//! Nothing in the song changes until then. The beats stay with the take for
//! as long as the app is open, so the tempo can be set again after a fix.

mod marks;
mod panel;
mod run;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use daw_core::{
    Command, DecodedAudio, OtherParts, Performance, TempoPlan, TimeSignature, beat_in_thirds,
    felt_beats_per_bar,
};
use daw_transcribe::beats::{Beat, BeatFinder, Search};
use eframe::egui;

use crate::edit::Sync;
use crate::{DawApp, SelectedClip};
use marks::{Marks, Verdict};
use run::Run;

/// How far the grid may stray from the playing when it follows easily. Too
/// little to hear, enough to leave a player's looseness out of the tempo.
const EASY: f64 = 0.010;

#[derive(Default)]
pub(crate) struct RecordingTempo {
    pub open: bool,
    take: Option<Take>,
}

/// A take whose tempo is being set.
struct Take {
    track: u64,
    clip: u64,
    run: Run,
    /// The meter its bars were counted in.
    meter: TimeSignature,
    finder: Option<Arc<BeatFinder>>,
    marks: Marks,
    /// As the app last found them, for starting over.
    found: Marks,
    undo: Vec<Marks>,
    job: Option<Job>,
    problem: Option<String>,
    /// Why the beats no longer fit the clip.
    stale: Option<&'static str>,
    /// A speed being typed or dragged, in beats a minute.
    typed: Option<f64>,
    bar: Option<u64>,
    every_beat: bool,
    others: Option<OtherParts>,
    /// The user listened to doubtful beats and vouches for them.
    checked: bool,
    plan: Option<Result<TempoPlan, &'static str>>,
    // What the window shows.
    view: (f64, f64),
    selected: Option<usize>,
    dragging: bool,
    menu_at: f64,
    clicks: bool,
    cursor: f64,
    playing: Option<Playing>,
}

/// Playing the take in the background: since when, and from where.
#[derive(Clone, Copy)]
struct Playing {
    since: f64,
    from: f64,
}

enum Reply {
    Found(Arc<BeatFinder>, Option<Vec<Beat>>, Search),
    Mixed(Arc<DecodedAudio>, f64),
    Failed(String),
}

struct Job {
    reply: mpsc::Receiver<Reply>,
    stop: Arc<AtomicBool>,
    listening: bool,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn start(
    name: &str,
    listening: bool,
    work: impl FnOnce(&AtomicBool) -> Reply + Send + 'static,
) -> Job {
    let (send, reply) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let failed = send.clone();
    if std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _ = send.send(work(&flag));
        })
        .is_err()
    {
        let _ = failed.send(Reply::Failed("Could not start listening.".to_owned()));
    }
    Job {
        reply,
        stop,
        listening,
    }
}

impl Take {
    fn new(track: u64, clip: u64, run: Run, meter: TimeSignature) -> Self {
        let mut take = Self {
            track,
            clip,
            view: (0.0, run.secs.clamp(1.0, 12.0)),
            run,
            meter,
            finder: None,
            marks: Marks::default(),
            found: Marks::default(),
            undo: Vec::new(),
            job: None,
            problem: None,
            stale: None,
            typed: None,
            bar: None,
            every_beat: false,
            others: None,
            checked: false,
            plan: None,
            selected: None,
            dragging: false,
            menu_at: 0.0,
            clicks: true,
            cursor: 0.0,
            playing: None,
        };
        take.listen();
        take
    }

    /// Hears the recording and finds its beats, away from the interface.
    fn listen(&mut self) {
        self.problem = None;
        self.finder = None;
        self.marks = Marks::default();
        self.found = Marks::default();
        self.undo.clear();
        self.checked = false;
        let run = self.run.clone();
        let search = Search {
            thirds: beat_in_thirds(self.meter),
            ..Search::default()
        };
        self.job = Some(start(
            "Finding beats",
            true,
            move |stop| match BeatFinder::listen(&run.listen_to(), stop) {
                Ok(finder) => {
                    let beats = finder.track(&search);
                    Reply::Found(Arc::new(finder), beats, search)
                }
                Err(error) => Reply::Failed(error.to_string()),
            },
        ));
    }

    /// Looks again near a tempo, keeping the beats placed by hand.
    fn search_again(&mut self, near_bpm: Option<f64>) {
        let Some(finder) = self.finder.clone() else {
            return;
        };
        let search = Search {
            near_bpm,
            thirds: beat_in_thirds(self.meter),
            fixed: self.marks.fixed(),
        };
        self.remember();
        self.job = Some(start("Finding beats", true, move |_| {
            let beats = finder.track(&search);
            Reply::Found(finder, beats, search)
        }));
    }

    /// Keeps the beats as they are, for Undo.
    fn remember(&mut self) {
        if self.undo.last() != Some(&self.marks) {
            self.undo.push(self.marks.clone());
        }
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
    }

    fn bar_beats(&self) -> usize {
        felt_beats_per_bar(self.meter) as usize
    }

    fn guess_bar_lines(&mut self) {
        if let Some(finder) = &self.finder
            && !self.marks.downbeat_by_hand
            && !self.marks.list.is_empty()
        {
            let beats: Vec<Beat> = self
                .marks
                .list
                .iter()
                .map(|m| Beat {
                    secs: m.secs,
                    sure: 1.0,
                    played: true,
                })
                .collect();
            self.marks.downbeat = finder.downbeat(&beats, self.bar_beats()).first;
        }
    }

    fn receive(&mut self, found: Option<Vec<Beat>>, search: &Search) {
        let Some(beats) = found else {
            self.problem = Some(if self.marks.list.is_empty() {
                "No steady beat found in this recording.".to_owned()
            } else {
                "No beat found at that speed.".to_owned()
            });
            return;
        };
        self.problem = None;
        // A bar line chosen by hand stays on the beat nearest to it.
        let kept = (self.marks.downbeat_by_hand)
            .then(|| self.marks.list.get(self.marks.downbeat).map(|m| m.secs))
            .flatten();
        let first = self.marks.list.is_empty();
        self.marks = Marks::found(&beats, &search.fixed);
        match kept.and_then(|secs| self.marks.nearest(secs)) {
            Some(i) => self.marks.start_bar_at(i, self.bar_beats()),
            None => self.guess_bar_lines(),
        }
        self.selected = None;
        self.checked = false;
        if first {
            self.found = self.marks.clone();
        }
    }

    /// The beats in song time, and what to do with them.
    fn performance(&self, others: OtherParts) -> Performance {
        Performance {
            beats: self
                .marks
                .list
                .iter()
                .map(|m| (m.secs + self.run.start_secs).max(0.0))
                .collect(),
            downbeat: self.marks.downbeat,
            bar: self.bar,
            slack: if self.every_beat { 0.0 } else { EASY },
            exact: (0..self.marks.list.len())
                .filter(|&i| self.marks.list[i].by_hand)
                .collect(),
            others,
        }
    }

    /// Whether the beats may set the tempo as they are.
    fn trusted(&self) -> bool {
        self.checked || self.marks.verdict() != Verdict::Unclear
    }
}

impl DawApp {
    /// Opens the window for the selected recording, with the beats it had if
    /// it was open for the same one before.
    pub(crate) fn open_recording_tempo(&mut self, now: f64) {
        let (Some(track), Some(SelectedClip::Audio(clip))) =
            (self.selected_track_id, self.selected_clip)
        else {
            self.set_status("Select an audio recording first.", true, now);
            return;
        };
        let run = match Run::find(&self.project, &self.audio_cache, track, clip) {
            Ok(run) => run,
            Err(reason) => {
                self.set_status(reason, true, now);
                return;
            }
        };
        let same = self
            .recording_tempo
            .take
            .as_ref()
            .is_some_and(|take| take.track == track && take.run.sounds_like(&run));
        if same {
            if let Some(take) = &mut self.recording_tempo.take {
                take.clip = clip;
                take.run = run;
            }
        } else {
            self.stop_recording_tempo_playback();
            let meter = self.meter_at(run.start_secs);
            self.recording_tempo.take = Some(Take::new(track, clip, run, meter));
        }
        self.recording_tempo.open = true;
    }

    fn meter_at(&self, secs: f64) -> TimeSignature {
        let tick = self.project.tempo_map().seconds_to_tick(secs);
        self.project.signature_map().at(tick)
    }

    /// Per frame: answers from the background, and changes to the song.
    fn update_recording_tempo(&mut self, ctx: &egui::Context, now: f64) {
        let Some(take) = &self.recording_tempo.take else {
            return;
        };
        let (track, clip) = (take.track, take.clip);
        let run = Run::find(&self.project, &self.audio_cache, track, clip);
        let meter = self.meter_at(take.run.start_secs);
        let previewing = self.samples.preview_active();
        if self.transport.playing_target(&self.project.transport) || self.recording_tempo_busy() {
            // One or the other, or the clicks fall on the wrong beats.
            self.stop_recording_tempo_playback();
        }
        let mut play = None;
        let Some(take) = &mut self.recording_tempo.take else {
            return;
        };
        match run {
            Ok(run) if run.sounds_like(&take.run) => {
                take.run = run;
                take.stale = None;
            }
            Ok(_) => take.stale = Some(CHANGED),
            Err(reason) => take.stale = Some(reason),
        }
        if meter != take.meter {
            let thirds = beat_in_thirds(meter) != beat_in_thirds(take.meter);
            take.meter = meter;
            if thirds && take.finder.is_some() && take.marks.fixed().is_empty() {
                // Beats are counted differently now.
                take.search_again(None);
            } else {
                take.guess_bar_lines();
            }
        }
        let reply = take.job.as_ref().map(|job| job.reply.try_recv());
        match reply {
            Some(Ok(reply)) => {
                take.job = None;
                match reply {
                    Reply::Found(finder, beats, search) => {
                        take.finder = Some(finder);
                        take.receive(beats, &search);
                    }
                    Reply::Mixed(audio, from) => play = Some((audio, from)),
                    Reply::Failed(error) => take.problem = Some(error),
                }
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                take.job = None;
                take.problem = Some("Listening stopped unexpectedly.".to_owned());
            }
            Some(Err(mpsc::TryRecvError::Empty)) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
            None => {}
        }
        if let Some(playing) = take.playing {
            take.cursor = playing.from + now - playing.since;
            if take.cursor >= take.run.secs {
                take.playing = None;
                take.cursor = playing.from;
            } else if previewing {
                // The browser took over the same speaker.
                take.playing = None;
            } else {
                ctx.request_repaint();
            }
        }
        if let Some((audio, from)) = play {
            take.playing = Some(Playing { since: now, from });
            self.send_command(Command::PreviewAudio(Some(audio)));
        }
    }

    /// Plays the take from the cursor, or stops it.
    fn toggle_recording_tempo_playback(&mut self) {
        let playing = self
            .recording_tempo
            .take
            .as_ref()
            .is_some_and(|take| take.playing.is_some());
        if playing {
            self.stop_recording_tempo_playback();
            return;
        }
        if self.recording_tempo_busy() {
            return;
        }
        self.stop_sample_preview();
        self.stop_song();
        let Some(take) = &mut self.recording_tempo.take else {
            return;
        };
        if take.job.is_some() {
            return;
        }
        let from = if take.cursor + 0.2 >= take.run.secs {
            0.0
        } else {
            take.cursor
        };
        let run = take.run.clone();
        let bar = take.bar_beats();
        let first = take.marks.downbeat % bar;
        let beats: Vec<(f64, bool)> = if take.clicks {
            take.marks
                .list
                .iter()
                .enumerate()
                .map(|(i, m)| (m.secs, i % bar == first))
                .collect()
        } else {
            Vec::new()
        };
        take.job = Some(start("Playing beats", false, move |_| {
            Reply::Mixed(Arc::new(run.with_clicks(from, &beats)), from)
        }));
    }

    fn stop_song(&mut self) {
        if self.transport.playing_target(&self.project.transport) {
            let tx = self.audio.engine.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, false, tx);
        }
    }

    pub(crate) fn stop_recording_tempo_playback(&mut self) {
        let Some(take) = &mut self.recording_tempo.take else {
            return;
        };
        if take.job.as_ref().is_some_and(|job| !job.listening) {
            take.job = None;
        }
        if take.playing.take().is_some() {
            self.send_command(Command::PreviewAudio(None));
        }
    }

    /// Puts the song's bars on the beats, as one undo step.
    fn apply_recording_tempo(&mut self, now: f64) {
        let Some(Ok(plan)) = self
            .recording_tempo
            .take
            .as_ref()
            .filter(|take| take.trusted() && take.job.is_none() && take.stale.is_none())
            .and_then(|take| take.plan.clone())
        else {
            return;
        };
        if self.recording_tempo_busy() {
            return;
        }
        self.stop_recording_tempo_playback();
        // The playhead would be somewhere else in the song all at once.
        self.stop_song();
        let result = self.edit(Sync::TRACKS, |app| app.project.apply_tempo_plan(&plan));
        if let Err(reason) = result {
            self.set_status(reason, true, now);
            return;
        }
        if self.edits.last_edit_rejected() {
            return;
        }
        self.recording_tempo.open = false;
        let (slow, fast) = (plan.slowest.round(), plan.fastest.round());
        let tempo = if slow == fast {
            format!("{slow} BPM")
        } else {
            format!("{slow} to {fast} BPM")
        };
        self.set_undoable_status(format!("The song follows the recording: {tempo}"), now);
    }

    /// Whether something else is changing the song or using its time.
    fn recording_tempo_busy(&self) -> bool {
        self.recording.timing_locked()
            || self.recording.is_finalizing()
            || self.edits.dragging()
            || self.clip_process.is_some()
            || self.track_render.is_some()
    }
}

const CHANGED: &str = "The recording changed since its beats were found.";
