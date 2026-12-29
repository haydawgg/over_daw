//! Rescue the recent performance onto the instruments that actually received it.
use super::phrase_buffer::{Domain, Position};
use super::*;
use std::{collections::BTreeMap, sync::Arc};

type Routes = Option<Arc<[u64]>>;
type SourcePitch = (Option<u8>, Option<u8>, u8);
type Held = (u64, u8, Routes);

#[derive(Default)]
pub(super) struct Part {
    pub(super) notes: Vec<MidiNote>,
    pub(super) controls: Vec<MidiControlPoint>,
}

impl DawApp {
    pub(super) fn remember_played_midi(
        &mut self,
        event: LiveMidiEvent,
        source: MidiSource,
        at_ns: u64,
        tempo: &TempoMap,
        connected: &[(u8, String)],
    ) {
        let hardware = matches!(source, MidiSource::Hardware { .. });
        let armed = self
            .project
            .tracks
            .iter()
            .any(|t| t.armed && t.accepts_clips());
        // Local keys can also play the selected instrument when nothing is
        // armed. Hardware follows its port, MPE zone and channel filters.
        let active = self.active_track_id();
        let eligible = |t: &daw_core::Track| {
            t.accepts_clips()
                && t.input_source == daw_core::TrackInputSource::Midi
                && if armed {
                    t.armed
                } else {
                    !hardware && Some(t.id) == active
                }
        };
        let matched = |t: &daw_core::Track| match source {
            MidiSource::Local => true,
            MidiSource::Hardware { port, channel } => accepts_midi_input(
                t,
                connected,
                1u8.checked_shl(u32::from(port)).unwrap_or(0),
                channel,
            ),
        };
        let mut routed = std::mem::take(&mut self.retro.route_scratch);
        routed.clear();
        let mut monitored = false;
        for t in self
            .project
            .tracks
            .iter()
            .filter(|t| eligible(t) && matched(t))
        {
            if t.monitor_input && !monitored {
                routed.clear();
                monitored = true;
            }
            if t.monitor_input || !monitored {
                routed.push(t.id);
            }
        }
        // With monitoring disabled the armed instrument can still capture.
        // The scratch vector is retained, and an unchanged route reuses its Arc.
        let targets = if !routed.is_empty() || armed {
            Some(self.retro.share_routes(&routed))
        } else {
            None
        };
        self.retro.route_scratch = routed;
        let port = match source {
            MidiSource::Local => None,
            MidiSource::Hardware { port, .. } => Some(port),
        };
        let pos = if self.project.transport.playing {
            let telemetry = self.latest_telemetry.filter(|t| t.playing);
            let region = telemetry
                .and_then(|t| t.held_section)
                .unwrap_or(self.project.transport.loop_region);
            let cycle = (region.enabled && region.is_valid()).then_some(region);
            let len = cycle.map_or(0, |r| r.length_ticks());
            let (pass, seek, cue) = telemetry.map_or((0, 0, 0), |t| {
                (t.loop_wraps, t.applied_seek_generation, t.cue_launched)
            });
            let linear = self.hardware_midi_tick(at_ns, tempo, pass, len);
            let base = pass.saturating_mul(len);
            let raw = linear.checked_sub(base);
            let song = match cycle {
                Some(r) if raw.is_none_or(|t| t >= r.end_tick) => {
                    r.start_tick + (linear.saturating_sub(r.start_tick) % len)
                }
                _ => raw.unwrap_or(linear),
            };
            Position {
                domain: Domain::Playing { seek, cue, cycle },
                song: Some(song),
                linear: Some(linear),
            }
        } else {
            Position {
                domain: Domain::Stopped,
                song: None,
                linear: None,
            }
        };
        self.retro.remember(
            RetroEvent {
                event,
                at_ns,
                channel: source.channel(),
                port,
                targets,
                song_tick: pos.song,
                linear: pos.linear,
            },
            pos,
            tempo,
        );
    }

    /// Unassigned input (e.g. a hardware keyboard before arming) may be
    /// rescued to a deliberately chosen track. Never use the first mic simply
    /// because it sits above the instrument.
    pub(crate) fn capture_fallback(&self) -> Option<u64> {
        let selected = self
            .active_track_id()
            .and_then(|id| self.project.track(id))
            .filter(|t| t.accepts_clips());
        selected
            .filter(|t| t.input_source == daw_core::TrackInputSource::Midi)
            .map(|t| t.id)
            .or_else(|| {
                self.project
                    .tracks
                    .iter()
                    .find(|t| {
                        t.armed
                            && t.accepts_clips()
                            && t.input_source == daw_core::TrackInputSource::Midi
                    })
                    .map(|t| t.id)
            })
            .or_else(|| selected.map(|t| t.id))
    }

    pub(crate) fn capture_retrospective_midi(&mut self, ui_time: f64) {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status(
                "Finish recording before capturing recent MIDI",
                true,
                ui_time,
            );
            return;
        }
        let playhead = self.transport.playhead_tick;
        let meter = self.project.signature_map();
        let phrase = self.retro.phrase(meter.at(playhead).ticks_per_bar());
        // Filtered hardware traffic before the first usable event must not
        // insert leading silence into a stopped performance.
        let Some(first) = phrase
            .iter()
            .find(|e| e.targets.as_ref().is_none_or(|t| !t.is_empty()))
        else {
            self.set_status("Play a phrase first, then Capture it", true, ui_time);
            return;
        };
        let anchor = meter.floor(playhead, self.timeline.snap);
        let tempo = self.project.tempo_map();
        let tick_of = |e: &RetroEvent| {
            e.song_tick.unwrap_or_else(|| {
                tempo.seconds_to_tick(
                    tempo.tick_to_seconds(anchor)
                        + e.at_ns.saturating_sub(first.at_ns) as f64 / 1e9,
                )
            })
        };
        if let Some(dest) = self.place_phrase(&phrase, tick_of, ui_time) {
            self.retro.finish_idea();
            self.set_undoable_status(format!("Captured phrase on {dest}"), ui_time);
        }
    }

    /// Adds an earlier idea at the playhead, on the instruments it was played
    /// on. One played along with the song keeps its place within the bar.
    pub(crate) fn recover_idea(&mut self, id: u64, ui_time: f64) {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            self.set_status("Finish recording before adding an idea", true, ui_time);
            return;
        }
        let Some(idea) = self.retro.all_ideas().into_iter().find(|i| i.id == id) else {
            return;
        };
        let Some(first) = idea.events.first() else {
            return;
        };
        let meter = self.project.signature_map();
        let playhead = self.transport.playhead_tick;
        let anchor = if first.song_tick.is_some() {
            meter.bar_tick(meter.bar_index(playhead))
        } else {
            meter.floor(playhead, self.timeline.snap)
        };
        let from = first
            .song_tick
            .map_or(0, |t| meter.bar_tick(meter.bar_index(t)));
        let tempo = self.project.tempo_map();
        let start = first.at_ns;
        let tick_of = |e: &RetroEvent| match e.song_tick {
            Some(t) => anchor.saturating_add(t.saturating_sub(from)),
            None => tempo.seconds_to_tick(
                tempo.tick_to_seconds(anchor) + e.at_ns.saturating_sub(start) as f64 / 1e9,
            ),
        };
        if let Some(dest) = self.place_phrase(&idea.events, tick_of, ui_time) {
            self.set_undoable_status(format!("Added idea to {dest}"), ui_time);
        }
    }

    /// Commits `phrase` as one undo step and returns where it went. On
    /// failure the status says why and the phrase stays available.
    fn place_phrase(
        &mut self,
        phrase: &[RetroEvent],
        tick_of: impl Fn(&RetroEvent) -> u64,
        ui_time: f64,
    ) -> Option<String> {
        let parts = pair_parts(phrase, tick_of, self.capture_fallback());
        if parts.is_empty() {
            self.set_status("No played notes to capture", true, ui_time);
            return None;
        }
        if parts.contains_key(&None) {
            self.set_status(
                "Phrase kept: select an instrument, then Capture again",
                true,
                ui_time,
            );
            return None;
        }
        if parts
            .keys()
            .flatten()
            .any(|&id| self.project.track(id).is_none_or(|t| !t.accepts_clips()))
        {
            self.set_status(
                "Phrase kept: restore or unfreeze the played track, then Capture again",
                true,
                ui_time,
            );
            return None;
        }
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let active = self.active_track_id();
        let count = parts.len();
        let mut selection = None;
        let mut names = Vec::with_capacity(count.min(2));
        for (id, part) in parts {
            let id = id.expect("validated destination");
            if count <= 2 {
                names.push(self.project.track(id).unwrap().name.clone());
            }
            let clip_id = insert_part(&mut self.project, id, part);
            if selection.is_none() || active == Some(id) {
                selection = Some((id, clip_id));
            }
        }
        // Reject an over-budget *edit* without losing the buffered performance.
        if !self.commit_edit(&before, crate::edit::Sync::NONE) {
            return None;
        }
        if let Some((t, c)) = selection {
            self.selected_track_id = Some(t);
            self.selected_clip = Some(SelectedClip::Midi(c));
        }
        self.sync_sequence_to_engine();
        Some(if count <= 2 {
            names.join(" + ")
        } else {
            format!("{count} tracks")
        })
    }
}

fn insert_part(project: &mut Project, track: u64, mut p: Part) -> u64 {
    let start = p
        .notes
        .iter()
        .map(|n| n.start_tick)
        .chain(p.controls.iter().map(|v| v.tick))
        .min()
        .unwrap();
    let end = p
        .notes
        .iter()
        .map(|n| n.start_tick.saturating_add(n.duration_ticks))
        .chain(p.controls.iter().map(|v| v.tick.saturating_add(1)))
        .max()
        .unwrap();
    let id = project
        .add_clip(
            track,
            "Captured Phrase",
            start,
            end.saturating_sub(start).max(1),
        )
        .expect("validated destination");
    p.notes.sort_by_key(|n| (n.start_tick, n.pitch, n.channel));
    for n in &mut p.notes {
        n.id = project.allocate_id();
        n.start_tick -= start;
    }
    for v in &mut p.controls {
        v.id = project.allocate_id();
        v.tick -= start;
    }
    p.controls.sort_by_key(|v| v.dispatch_key());
    let clip = project.clip_mut(track, id).unwrap();
    clip.notes = p.notes;
    clip.control_events = p.controls;
    id
}

fn on_routes(routes: &Routes, fallback: Option<u64>, mut f: impl FnMut(Option<u64>)) {
    match routes {
        Some(ids) => ids.iter().for_each(|&id| f(Some(id))),
        None => f(fallback),
    }
}

pub(super) fn pair_parts(
    events: &[RetroEvent],
    tick_of: impl Fn(&RetroEvent) -> u64,
    fallback: Option<u64>,
) -> BTreeMap<Option<u64>, Part> {
    let mut parts = BTreeMap::<Option<u64>, Part>::new();
    let mut held = BTreeMap::<SourcePitch, VecDeque<Held>>::new();
    let mut last = 0;
    let finish = |parts: &mut BTreeMap<Option<u64>, Part>,
                  channel,
                  pitch,
                  (start, velocity, targets): Held,
                  t: u64| {
        on_routes(&targets, fallback, |id| {
            parts.entry(id).or_default().notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                channel,
                start_tick: start,
                duration_ticks: t.saturating_sub(start).max(1),
            })
        });
    };
    for e in events {
        let t = tick_of(e);
        last = last.max(t);
        let (port, channel) = (e.port, e.channel);
        let control = match e.event {
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                held.entry((port, channel, pitch)).or_default().push_back((
                    t,
                    velocity,
                    e.targets.clone(),
                ));
                None
            }
            LiveMidiEvent::NoteOff { pitch } => {
                if let Some(h) = held
                    .get_mut(&(port, channel, pitch))
                    .and_then(VecDeque::pop_front)
                {
                    finish(&mut parts, channel, pitch, h, t)
                }
                None
            }
            LiveMidiEvent::AllNotesOff => {
                for ((p, c, pitch), q) in &mut held {
                    if (*p, *c) == (port, channel) {
                        for h in q.drain(..) {
                            finish(&mut parts, *c, *pitch, h, t)
                        }
                    }
                }
                None
            }
            LiveMidiEvent::ControlChange { cc, value } => {
                Some((MidiControlKind::ControlChange(cc), i16::from(value)))
            }
            LiveMidiEvent::PitchBend(b) => Some((MidiControlKind::PitchBend, b)),
            LiveMidiEvent::ChannelPressure { value } => {
                Some((MidiControlKind::ChannelPressure, i16::from(value)))
            }
            LiveMidiEvent::PolyPressure { pitch, value } => {
                Some((MidiControlKind::PolyPressure(pitch), i16::from(value)))
            }
        };
        if let Some((kind, value)) = control.filter(|(k, _)| k.is_persistable()) {
            on_routes(&e.targets, fallback, |id| {
                parts
                    .entry(id)
                    .or_default()
                    .controls
                    .push(MidiControlPoint {
                        id: 0,
                        tick: t,
                        kind,
                        value: kind.clamp_value(value),
                        channel,
                    })
            });
        }
    }
    for ((_, channel, pitch), q) in held {
        for h in q {
            finish(&mut parts, channel, pitch, h, last)
        }
    }
    parts.retain(|_, p| !p.notes.is_empty());
    parts
}
