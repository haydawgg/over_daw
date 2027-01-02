//! Recording over existing clips: the new pass replaces what was underneath
//! instead of playing on top of it, and nothing already recorded is lost.

use super::*;

/// A leftover shorter than this after the new take is the ragged end of a
/// repeated pass, not music the user kept on purpose.
const RAGGED_END_TICKS: u64 = PPQ as u64;

/// What happened to the clips a new recording landed on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplacedClips {
    /// Earlier takes now selectable in the new clip's take list.
    pub stacked_takes: usize,
    /// Clips that could not become takes and were muted in place.
    pub muted: usize,
}

fn numbered(count: usize) -> String {
    format!("Take {}", count + 1)
}

impl AudioClip {
    /// Whether this clip is a plain window into its file, so an `AudioTake`
    /// (file and offset only) describes its sound completely.
    fn is_plain_take(&self) -> bool {
        !self.looped
            && !self.follow_tempo
            && self.warp_markers.is_empty()
            && self.pitch_semitones == 0
            && self.detune_cents == 0.0
            && self.fade_in_ticks == 0
            && self.fade_out_ticks == 0
            && (self.gain - default_audio_clip_gain()).abs() < 1.0e-4
    }

    /// Whether this is a clip with takes whose recordings run at their own
    /// speed, so another take can join them. Its fades, level and pitch are
    /// the comp's, not the takes'.
    fn is_comp_piece(&self) -> bool {
        self.takes.len() > 1 && !self.looped && !self.follow_tempo && self.warp_markers.is_empty()
    }

    /// Puts this recording's passes after the `earlier` takes.
    fn stack_on(&mut self, earlier: Vec<AudioTake>) {
        let mut passes = self.stored_takes();
        self.active_take = self.active_take.min(passes.len() - 1) + earlier.len();
        self.takes = earlier;
        for mut take in passes.drain(..) {
            take.name = numbered(self.takes.len());
            self.takes.push(take);
        }
    }

    /// The take list with the active take brought up to date, or this clip's
    /// recording as its only take. The clip carries slips and relinks made
    /// since the take was selected.
    pub(super) fn stored_takes(&self) -> Vec<AudioTake> {
        let playing = |name: String| AudioTake {
            recording_gaps: self.recording_gaps.clone(),
            recording_errors: self.recording_errors,
            name,
            file_path: self.file_path.clone(),
            offset_secs: self.offset_secs,
        };
        let mut takes = self.takes.clone();
        match takes.len() {
            0 => takes.push(playing(numbered(0))),
            count => {
                let active = &mut takes[self.active_take.min(count - 1)];
                *active = playing(std::mem::take(&mut active.name));
            }
        }
        takes
    }
}

/// One take list for a comp made of `pieces`, starting at tick `at`. `None` unless every piece holds the same
/// takes in the same order at the same place in the song.
fn joined_takes(pieces: &[AudioClip], at: u64, tempo: &TempoMap) -> Option<Vec<AudioTake>> {
    let at_start = |piece: &AudioClip| -> Vec<AudioTake> {
        let back = tempo.tick_to_seconds(piece.start_tick) - tempo.tick_to_seconds(at);
        let mut takes = piece.stored_takes();
        for take in &mut takes {
            take.offset_secs -= back;
        }
        takes
    };
    let joined = at_start(pieces.first()?);
    let same = |a: &AudioTake, b: &AudioTake| {
        a.file_path == b.file_path && (a.offset_secs - b.offset_secs).abs() < 0.25
    };
    let agree = joined.iter().all(|take| take.offset_secs > -5.0e-4)
        && pieces[1..].iter().all(|piece| {
            let takes = at_start(piece);
            takes.len() == joined.len() && takes.iter().zip(&joined).all(|(a, b)| same(a, b))
        });
    agree.then(|| {
        joined
            .into_iter()
            .map(|take| AudioTake {
                offset_secs: take.offset_secs.max(0.0),
                ..take
            })
            .collect()
    })
}

/// How an earlier recording joins the take list of a new one.
struct StackedTakes {
    takes: Vec<MidiTake>,
    sources: Vec<MidiSource>,
    color: Option<u8>,
}

impl StackedTakes {
    /// The takes of one clip that starts with the new one.
    fn of_clip(old: Clip) -> Self {
        let sources = (0..old.takes.len().max(1)).map(|i| old.source(i)).collect();
        let mut takes = old.takes;
        if takes.is_empty() {
            takes.push(MidiTake {
                name: numbered(0),
                ..MidiTake::default()
            });
        }
        let active = old.active_take.min(takes.len() - 1);
        takes[active].notes = old.notes;
        takes[active].control_events = old.control_events;
        Self {
            takes,
            sources,
            color: old.color,
        }
    }

    /// The takes of a comp, which is several clips cut from the same takes,
    /// put together again between `start` and `end`.
    fn of_comp(pieces: &[Clip], start: u64, end: u64, allocate: &mut impl FnMut() -> u64) -> Self {
        let mut stacked = Self {
            takes: Vec::new(),
            sources: Vec::new(),
            color: pieces
                .iter()
                .min_by_key(|c| c.start_tick)
                .and_then(|c| c.color),
        };
        for JoinedTake { source, take } in
            joined_midi_takes(pieces, start..end, &HashSet::new(), allocate)
        {
            stacked.sources.push(source);
            stacked.takes.push(take);
        }
        rename_doubles(&mut stacked.takes);
        stacked
    }
}

impl Clip {
    /// Whether a `MidiTake` (visible notes and controllers) describes this
    /// clip completely, with nothing hidden behind a trimmed edge.
    fn is_plain_take(&self) -> bool {
        !self.looped
            && self.offset_ticks == 0
            && self.trimmed_notes.is_empty()
            && self.trimmed_control_events.is_empty()
            && self.trimmed_takes.is_empty()
            && self
                .notes
                .iter()
                .all(|note| note.end_tick() <= self.length_ticks)
            && self
                .control_events
                .iter()
                .all(|point| point.tick < self.length_ticks)
    }
}

/// Where an overdub over several clips went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverdubbedComp {
    /// There is no comp under it.
    NoComp,
    /// Some of it was played where the comp has no clip. Nothing changed.
    Outside,
    /// Into the clips of the comp, this one first.
    Into(u64),
}

impl Project {
    /// Adds notes and controllers, in song ticks, to the clips of a MIDI comp
    /// where they were played during `window`. A note held from one clip into
    /// the next is cut there, as comping does.
    pub fn overdub_midi_comp(
        &mut self,
        track_id: u64,
        window: (u64, u64),
        notes: &[MidiNote],
        points: &[MidiControlPoint],
    ) -> OverdubbedComp {
        let Some(track) = self.track(track_id).filter(|t| !t.is_frozen()) else {
            return OverdubbedComp::NoComp;
        };
        let end = |c: &Clip| c.start_tick.saturating_add(c.length_ticks);
        let mut pieces: Vec<(u64, u64, u64)> = track
            .clips
            .iter()
            .filter(|c| !c.muted && c.pattern.is_none() && !c.looped && c.takes.len() > 1)
            .filter(|c| c.start_tick < window.1 && window.0 < end(c))
            .map(|c| (c.start_tick, end(c), c.id))
            .collect();
        pieces.sort_unstable();
        if pieces.len() < 2 || pieces.windows(2).any(|p| p[1].0 < p[0].1) {
            return OverdubbedComp::NoComp;
        }
        let piece_at = |tick: u64| pieces.iter().find(|(a, b, _)| (*a..*b).contains(&tick));
        let mut parts: Vec<(u64, MidiNote)> = Vec::new();
        for note in notes {
            let (mut from, to) = (note.start_tick, note.end_tick());
            while from < to {
                let Some(&(start, end, clip)) = piece_at(from) else {
                    return OverdubbedComp::Outside;
                };
                let until = to.min(end);
                parts.push((
                    clip,
                    MidiNote {
                        start_tick: from - start,
                        duration_ticks: until - from,
                        ..*note
                    },
                ));
                from = until;
            }
        }
        if points.iter().any(|p| piece_at(p.tick).is_none()) {
            return OverdubbedComp::Outside;
        }
        let first = parts
            .iter()
            .map(|(clip, _)| *clip)
            .chain(points.iter().filter_map(|p| Some(piece_at(p.tick)?.2)))
            .min_by_key(|clip| pieces.iter().position(|p| p.2 == *clip));
        let Some(first) = first else {
            return OverdubbedComp::NoComp;
        };
        let points: Vec<(u64, MidiControlPoint)> = points
            .iter()
            .filter_map(|p| {
                let &(start, _, clip) = piece_at(p.tick)?;
                let tick = p.tick - start;
                Some((clip, MidiControlPoint { tick, ..*p }))
            })
            .collect();
        for (clip, n) in parts {
            self.add_note_with_channel(
                track_id,
                clip,
                n.pitch,
                n.velocity,
                n.start_tick,
                n.duration_ticks,
                n.channel,
            );
        }
        for (clip, p) in points {
            self.add_control_point_with_channel(track_id, clip, p.kind, p.tick, p.value, p.channel);
        }
        for &(_, _, clip) in &pieces {
            if let Some(clip) = self.clip_mut(track_id, clip) {
                clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
            }
        }
        OverdubbedComp::Into(first)
    }

    /// Makes the just-recorded audio clip `clip_id` replace the audible audio
    /// clips it covers. Clips crossing its edges are cut there and keep
    /// playing outside it. An earlier recording that starts with the new one
    /// joins its take list, with the new pass active, and so do the pieces of
    /// a comp; anything else covered is muted. Clips the user had already
    /// muted are left alone.
    pub fn replace_audio_under(&mut self, track_id: u64, clip_id: u64) -> ReplacedClips {
        let mut result = ReplacedClips::default();
        let Some(new) = self.audio_clip(track_id, clip_id) else {
            return result;
        };
        let (start, end) = (new.start_tick, new.end_tick());
        for cut in [start, end] {
            while let Some(id) = self.track(track_id).and_then(|track| {
                track
                    .audio_clips
                    .iter()
                    .find(|c| {
                        c.id != clip_id
                            && !c.muted
                            && c.start_tick < cut
                            && cut < c.end_tick()
                            && !(cut == end
                                && (c.start_tick == start && c.is_plain_take()
                                    || c.is_comp_piece())
                                && c.end_tick() - end < RAGGED_END_TICKS)
                    })
                    .map(|c| c.id)
            }) {
                if self.split_audio_clip(track_id, id, cut).is_none() {
                    break;
                }
            }
        }
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_frozen()) else {
            return result;
        };
        let covered: Vec<u64> = track
            .audio_clips
            .iter()
            .filter(|c| c.id != clip_id && !c.muted && c.start_tick >= start && c.start_tick < end)
            .map(|c| c.id)
            .collect();
        if let [only] = covered[..]
            && let Some(index) = track
                .audio_clips
                .iter()
                .position(|c| c.id == only && c.start_tick == start && c.is_plain_take())
        {
            let old = track.audio_clips.remove(index);
            let takes = old.stored_takes();
            result.stacked_takes = takes.len();
            if let Some(new) = track.audio_clips.iter_mut().find(|c| c.id == clip_id) {
                new.stack_on(takes);
                new.color = old.color;
            }
            return result;
        }
        if let Some(stacked) = self.stack_on_comp(track_id, clip_id, &covered) {
            result.stacked_takes = stacked;
            return result;
        }
        let Some(track) = self.track_mut(track_id) else {
            return result;
        };
        for clip in &mut track.audio_clips {
            if covered.contains(&clip.id) {
                clip.muted = true;
                result.muted += 1;
            }
        }
        result
    }

    /// Records over a comp, which is several clips cut from the same takes,
    /// as over one clip: the new take joins the others in their take list.
    /// Where the clips under it hold different takes, the new clip is cut so
    /// each part offers the takes sung there. The comp itself is kept as a
    /// version, so its choices, fades and levels are not lost. Returns how
    /// many takes were there, or `None` (project unchanged) when the clips
    /// cannot share take lists.
    fn stack_on_comp(&mut self, track_id: u64, clip_id: u64, covered: &[u64]) -> Option<usize> {
        let tempo = self.tempo_map();
        let track = self.track(track_id)?;
        let mut pieces: Vec<AudioClip> = track
            .audio_clips
            .iter()
            .filter(|c| covered.contains(&c.id))
            .cloned()
            .collect();
        pieces.sort_by_key(|c| c.start_tick);
        if !pieces.iter().any(|c| c.takes.len() > 1)
            || !pieces
                .iter()
                .all(|c| c.is_plain_take() || c.is_comp_piece())
        {
            return None;
        }
        // Neighbours with the same takes share a list.
        let start = self.audio_clip(track_id, clip_id)?.start_tick;
        let mut lists: Vec<(u64, Vec<AudioTake>, Option<u8>)> = Vec::new();
        let mut from = 0;
        while from < pieces.len() {
            let mut at = if from == 0 {
                start
            } else {
                pieces[from].start_tick
            };
            if joined_takes(&pieces[from..=from], at, &tempo).is_none() {
                at = pieces[from].start_tick;
            }
            let mut to = from + 1;
            while to < pieces.len() && joined_takes(&pieces[from..=to], at, &tempo).is_some() {
                to += 1;
            }
            let takes = joined_takes(&pieces[from..to], at, &tempo)?;
            lists.push((at, takes, pieces[from].color));
            from = to;
        }
        let stacked = lists.iter().map(|(_, takes, _)| takes.len()).max()?;
        let mut trial = self.clone();
        if !trial.keep_comp_before_take(track_id, clip_id, stacked + 1) {
            return None;
        }
        trial
            .track_mut(track_id)?
            .audio_clips
            .retain(|c| !covered.contains(&c.id));
        let mut parts = Vec::with_capacity(lists.len());
        let mut part = clip_id;
        for (at, ..) in &lists {
            if *at > start {
                part = *trial.split_audio_clip(track_id, part, *at)?.last()?;
            }
            parts.push(part);
        }
        for (part, (_, takes, color)) in parts.into_iter().zip(lists) {
            let new = trial.audio_clip_mut(track_id, part)?;
            new.stack_on(takes);
            new.color = color;
        }
        *self = trial;
        Some(stacked)
    }

    /// MIDI counterpart of [`Self::replace_audio_under`]. `recorded` is the
    /// absolute span actually performed: the new clip is padded to whole bars,
    /// so notes already in that padding are copied into the new take rather
    /// than silenced. Step patterns are a separate layer and keep playing.
    /// A comp made of several clips joins the take list as a single clip does,
    /// and is kept as a version, so its choices are not lost.
    pub fn replace_midi_under(
        &mut self,
        track_id: u64,
        clip_id: u64,
        recorded: (u64, u64),
    ) -> ReplacedClips {
        let mut result = ReplacedClips::default();
        self.name_midi_recordings(&[track_id]);
        // Cutting strikes held notes again, so a comp is kept uncut.
        let uncut = self.clone();
        let Some(new) = self.clip(track_id, clip_id) else {
            return result;
        };
        let (start, end) = (
            new.start_tick,
            new.start_tick.saturating_add(new.length_ticks),
        );
        let replaceable = move |c: &Clip| c.id != clip_id && !c.muted && c.pattern.is_none();
        for cut in [start, end] {
            while let Some(id) = self.track(track_id).and_then(|track| {
                track
                    .clips
                    .iter()
                    .find(|c| {
                        replaceable(c)
                            && c.start_tick < cut
                            && cut < c.start_tick.saturating_add(c.length_ticks)
                    })
                    .map(|c| c.id)
            }) {
                if self.split_midi_clip(track_id, id, cut).is_none() {
                    break;
                }
            }
        }
        // Recorded over a comp: whether it could be kept.
        let is_comp = |t: &Track| {
            let covered = || {
                t.clips
                    .iter()
                    .filter(|c| replaceable(c) && c.start_tick >= start && c.start_tick < end)
            };
            let alone = covered().count() == 1
                && covered().all(|c| c.start_tick == start && c.is_plain_take());
            !alone && covered().any(|c| c.takes.len() > 1)
        };
        let comp_kept = self
            .track(track_id)
            .is_some_and(|t| !t.is_frozen() && is_comp(t))
            && {
                let mut kept = uncut;
                let takes = kept.track(track_id).map_or(0, |t| {
                    let under = t.clips.iter().filter(|c| {
                        replaceable(c)
                            && c.start_tick < end
                            && start < c.start_tick.saturating_add(c.length_ticks)
                    });
                    under.map(|c| c.takes.len()).max().unwrap_or(0)
                });
                let done = kept.keep_comp_before_take(track_id, clip_id, takes + 1);
                let versions = kept.track(track_id).map(|t| t.take_versions.clone());
                if done && let (Some(track), Some(versions)) = (self.track_mut(track_id), versions)
                {
                    track.take_versions = versions;
                }
                self.next_id = self.next_id.max(kept.next_id);
                done
            };
        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            id
        };
        let Some(track) = self.track_mut(track_id).filter(|t| !t.is_frozen()) else {
            return result;
        };
        // A copy, so a loop that cannot stack stays a loop when it is muted.
        let covered: Vec<Clip> = track
            .clips
            .iter()
            .filter(|c| replaceable(c) && c.start_tick >= start && c.start_tick < end)
            .cloned()
            .map(|mut c| {
                c.materialize_loop(&mut allocate);
                c
            })
            .collect();

        // Outside the performance the earlier music is still what plays.
        let mut kept_notes = Vec::new();
        let mut kept_controls = Vec::new();
        for (from, to) in [(start, recorded.0.min(end)), (recorded.1.max(start), end)] {
            for old in &covered {
                let old_end = old.start_tick.saturating_add(old.length_ticks);
                let (from, to) = (from.max(old.start_tick), to.min(old_end));
                if from >= to {
                    continue;
                }
                let (local, shift) = (from - old.start_tick, from - start);
                let local_end = to - old.start_tick;
                kept_notes.extend(
                    Self::notes_in_range(&old.notes, local, local_end)
                        .into_iter()
                        .map(|note| MidiNote {
                            id: allocate(),
                            start_tick: note.start_tick + shift,
                            ..note
                        }),
                );
                kept_controls.extend(
                    Self::controls_in_range(&old.control_events, local, local_end)
                        .into_iter()
                        .map(|point| MidiControlPoint {
                            id: allocate(),
                            tick: point.tick + shift,
                            ..point
                        }),
                );
            }
        }

        // A note in the bar padding can depend on a bend, pedal or program
        // inside the replaced performance. Restore the original state only
        // on channels that actually resume, before their authored events.
        let resume = recorded.1.max(start);
        if resume < end {
            let at = resume - start;
            let channel = track.midi_output_channel;
            let channels = kept_notes
                .iter()
                .filter(|n| n.start_tick >= at)
                .map(|n| n.channel.unwrap_or(channel))
                .collect();
            for mut p in
                control_time::punch_out_setup(track, clip_id, recorded.0, resume, &channels)
            {
                p.id = allocate();
                p.tick = at;
                kept_controls.push(p);
            }
        }

        let stack = match &covered[..] {
            [old] if old.start_tick == start && old.is_plain_take() => {
                Some(StackedTakes::of_clip(old.clone()))
            }
            pieces if comp_kept => Some(StackedTakes::of_comp(pieces, start, end, &mut allocate)),
            _ => None,
        };
        if stack.is_some() {
            track
                .clips
                .retain(|c| covered.iter().all(|old| old.id != c.id));
        } else {
            for clip in &mut track.clips {
                if covered.iter().any(|old| old.id == clip.id) {
                    clip.muted = true;
                    result.muted += 1;
                }
            }
        }
        if let Some(new) = track.clips.iter_mut().find(|c| c.id == clip_id) {
            new.notes.extend(kept_notes);
            new.notes.sort_by_key(|note| (note.start_tick, note.pitch));
            new.control_events.extend(kept_controls);
            new.control_events.sort_by_key(|point| point.tick);
            if let Some(active) = new.takes.get_mut(new.active_take) {
                active.notes = new.notes.clone();
                active.control_events = new.control_events.clone();
            }
            if let Some(old) = stack {
                let StackedTakes {
                    mut takes,
                    mut sources,
                    color,
                } = old;
                result.stacked_takes = takes.len();
                sources.resize(takes.len(), MidiSource::default());
                sources.extend((0..new.takes.len().max(1)).map(|i| new.source(i)));
                if new.takes.is_empty() {
                    new.takes.push(MidiTake {
                        name: String::new(),
                        notes: new.notes.clone(),
                        control_events: new.control_events.clone(),
                    });
                    new.active_take = 0;
                }
                new.active_take += takes.len();
                for mut take in std::mem::take(&mut new.takes) {
                    take.name = numbered(takes.len());
                    takes.push(take);
                }
                new.takes = takes;
                new.sources = sources;
                new.color = color;
            }
        }
        self.next_id = next_id;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BAR: u64 = PPQ as u64 * 4;

    fn empty_project() -> Project {
        let mut project = Project::default();
        project.tracks[0].clips.clear();
        project
    }

    fn audio(project: &mut Project, file: &str, start: u64, len: u64) -> u64 {
        let track = project.tracks[0].id;
        project
            .add_audio_clip(track, "Take", file, start, len)
            .unwrap()
    }

    /// `(start, end, file)` of everything that can be heard.
    fn audible(project: &Project) -> Vec<(u64, u64, String)> {
        let mut out: Vec<_> = project.tracks[0]
            .audio_clips
            .iter()
            .filter(|c| !c.muted)
            .map(|c| (c.start_tick, c.end_tick(), c.file_path.clone()))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn re_recording_the_same_bars_stacks_takes_and_plays_only_the_newest() {
        let mut project = empty_project();
        let track = project.tracks[0].id;
        audio(&mut project, "a.wav", BAR, BAR * 2 + 40);
        // Takes never stop on exactly the same tick.
        let second = audio(&mut project, "b.wav", BAR, BAR * 2);
        let result = project.replace_audio_under(track, second);
        assert_eq!((result.stacked_takes, result.muted), (1, 0));
        let third = audio(&mut project, "c.wav", BAR, BAR * 2 + 90);
        assert_eq!(project.replace_audio_under(track, third).stacked_takes, 2);

        assert_eq!(
            audible(&project),
            [(BAR, BAR * 3 + 90, "c.wav".to_owned())],
            "one clip, newest take"
        );
        let clip = project.audio_clip(track, third).unwrap();
        let takes: Vec<_> = clip
            .takes
            .iter()
            .map(|t| (t.name.as_str(), t.file_path.as_str()))
            .collect();
        assert_eq!(
            takes,
            [
                ("Take 1", "a.wav"),
                ("Take 2", "b.wav"),
                ("Take 3", "c.wav")
            ]
        );
        assert_eq!(clip.active_take, 2);
        assert!(project.set_audio_clip_take(track, third, 0));
        assert_eq!(audible(&project)[0].2, "a.wav");
    }

    #[test]
    fn a_punch_inside_a_take_keeps_the_audio_around_it() {
        let mut project = empty_project();
        let track = project.tracks[0].id;
        audio(&mut project, "long.wav", 0, BAR * 4);
        let punch = audio(&mut project, "punch.wav", BAR, BAR);
        let result = project.replace_audio_under(track, punch);
        assert_eq!(result.stacked_takes, 1);
        assert_eq!(
            audible(&project),
            [
                (0, BAR, "long.wav".to_owned()),
                (BAR, BAR * 2, "punch.wav".to_owned()),
                (BAR * 2, BAR * 4, "long.wav".to_owned()),
            ]
        );
        // The replaced bar is the same audio at the same place as a take.
        let bar_secs = project.tempo_map().tick_to_seconds(BAR);
        let take = &project.audio_clip(track, punch).unwrap().takes[0];
        assert!((take.offset_secs - bar_secs).abs() < 1.0e-9);
    }

    #[test]
    fn covered_audio_that_is_not_a_plain_take_is_muted_not_deleted() {
        let mut project = empty_project();
        let track = project.tracks[0].id;
        let quiet = audio(&mut project, "quiet.wav", 0, BAR);
        project.audio_clip_mut(track, quiet).unwrap().gain = 0.5;
        let guide = audio(&mut project, "guide.wav", 0, BAR * 2);
        project.audio_clip_mut(track, guide).unwrap().muted = true;
        let new = audio(&mut project, "new.wav", 0, BAR);
        assert_eq!(
            project.replace_audio_under(track, new),
            ReplacedClips {
                stacked_takes: 0,
                muted: 1
            }
        );
        assert_eq!(audible(&project), [(0, BAR, "new.wav".to_owned())]);
        assert_eq!(project.audio_clip(track, quiet).unwrap().gain, 0.5);
        assert_eq!(
            project.audio_clip(track, guide).unwrap().length_ticks,
            BAR * 2,
            "a muted guide is not cut"
        );
    }

    fn midi(project: &mut Project, start: u64, len: u64, notes: &[(u8, u64)]) -> u64 {
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Rec", start, len).unwrap();
        for &(pitch, at) in notes {
            project
                .add_note_with_channel(track, clip, pitch, 100, at, 100, None)
                .unwrap();
        }
        clip
    }

    #[test]
    fn midi_replace_stacks_takes_and_keeps_notes_outside_the_performance() {
        let mut project = empty_project();
        let track = project.tracks[0].id;
        midi(
            &mut project,
            0,
            BAR * 2,
            &[(60, 0), (62, BAR), (64, BAR + 1000)],
        );
        // Recording ran for the first half of the second bar only.
        let new = midi(&mut project, BAR, BAR, &[(72, 0)]);
        let result = project.replace_midi_under(track, new, (BAR, BAR + 960));
        assert_eq!((result.stacked_takes, result.muted), (1, 0));
        let clip = project.clip(track, new).unwrap();
        let pitches = |notes: &[MidiNote]| notes.iter().map(|n| n.pitch).collect::<Vec<_>>();
        assert_eq!(pitches(&clip.notes), [72, 64]);
        assert_eq!(pitches(&clip.takes[0].notes), [62, 64]);
        assert_eq!(clip.takes[1].notes, clip.notes);
        assert_eq!(clip.active_take, 1);
        assert_eq!(project.tracks[0].clips.len(), 2);
        // Every note in the project still has its own ID.
        let mut ids: Vec<u64> = project.tracks[0]
            .clips
            .iter()
            .flat_map(|c| c.notes.iter().map(|n| n.id))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn midi_replace_leaves_step_patterns_playing() {
        let mut project = empty_project();
        let track = project.tracks[0].id;
        let steps = midi(&mut project, 0, BAR, &[(36, 0)]);
        project.clip_mut(track, steps).unwrap().pattern =
            Some(Box::new(crate::steps::Pattern::default()));
        let new = midi(&mut project, 0, BAR, &[(72, 0)]);
        assert_eq!(
            project.replace_midi_under(track, new, (0, BAR)),
            ReplacedClips::default()
        );
        assert!(!project.clip(track, steps).unwrap().muted);
    }
}
