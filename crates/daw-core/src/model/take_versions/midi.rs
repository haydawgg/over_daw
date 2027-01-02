//! Versions of MIDI takes. They follow the same rules as audio ones, with
//! these differences:
//! - Notes are edited in place, so a take is recognised by the recording it
//!   was cut from ([`MidiSource`]), not by what is in it.
//! - A part with a single take is not a choice. It keeps the notes it has
//!   now, whatever version plays; only its mute setting goes along. Step
//!   patterns are a layer of their own and never part of a version.
//! - Cutting MIDI strikes held notes again, so a version's clips are never
//!   cut to offer a newer take. A take that covers part of a clip is offered
//!   on all of it, silent where nothing was played.
//! - An overdub or an edit changes notes that only the track had. When a
//!   switch would lose some, what played is kept as a version first.
//! - Clips that were linked when the version was saved are linked again,
//!   unless the other copies have changed since. Copies elsewhere follow a
//!   switch as they follow any edit.

use super::*;
use crate::model::comp_expression::{carry_at_split, neutral};
use serde::Serializer;

pub(super) const UNSAVED_AND_FULL: &str = "This would lose notes that are in no version, and the track already keeps 32. Delete a version or save over one first";

/// Writes the clips on one line: every version holds all notes again, and a
/// line per value would take three times the room in the song file.
pub(super) fn compact<S: Serializer>(clips: &[Clip], to: S) -> Result<S::Ok, S::Error> {
    serde_json::value::to_raw_value(clips)
        .map_err(serde::ser::Error::custom)?
        .serialize(to)
}

impl Clip {
    /// Where its known recordings lie, the playing one first.
    fn sources(&self) -> impl Iterator<Item = MidiSource> + '_ {
        let playing = self.active_take.min(self.takes.len().saturating_sub(1));
        let others = (0..self.takes.len()).filter(move |&i| i != playing);
        std::iter::once(playing)
            .chain(others)
            .map(|i| self.source(i))
            .filter(|s| s.id != 0)
    }

    /// Notes and controllers of take `index`, or of the clip without takes.
    /// The clip's own are right for the playing take.
    fn take_events(&self, index: usize) -> (&[MidiNote], &[MidiControlPoint]) {
        match self.takes.get(index) {
            Some(take) if index != self.active_take => (&take.notes, &take.control_events),
            _ => (&self.notes, &self.control_events),
        }
    }

    /// Every ID in the clip: its own and those of its events.
    pub(in crate::model) fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        fn events<'a>(
            notes: &'a [MidiNote],
            points: &'a [MidiControlPoint],
        ) -> impl Iterator<Item = u64> + 'a {
            notes
                .iter()
                .map(|n| n.id)
                .chain(points.iter().map(|p| p.id))
        }
        std::iter::once(self.id)
            .chain(events(&self.notes, &self.control_events))
            .chain(events(&self.trimmed_notes, &self.trimmed_control_events))
            .chain(
                self.takes
                    .iter()
                    .chain(&self.trimmed_takes)
                    .flat_map(|t| events(&t.notes, &t.control_events)),
            )
            .chain(self.sources.iter().map(|s| s.id))
    }
}

impl VersionClip for Clip {
    type Recording<'a> = u64;
    type Take = MidiSource;
    const LANES_HOLD_ALL: bool = true;

    fn on(track: &Track) -> &[Self] {
        &track.clips
    }

    fn id(&self) -> u64 {
        self.id
    }

    fn set_id(&mut self, id: u64) {
        // A clip without takes is known by its ID.
        if self.takes.is_empty() {
            self.sources = vec![self.source(0)];
        }
        self.id = id;
    }

    fn start(&self) -> u64 {
        self.start_tick
    }

    fn length(&self) -> u64 {
        self.length_ticks
    }

    fn muted(&self) -> bool {
        self.muted
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn has_choice(&self) -> bool {
        self.takes.len() > 1
    }

    fn cycle(&self) -> Option<u64> {
        // Repetitions are found by their place, which counts through them.
        None
    }

    fn recordings(&self) -> impl Iterator<Item = u64> {
        self.sources().map(|s| s.id)
    }

    fn starts(&self) -> impl Iterator<Item = (u64, u64)> {
        let hidden = self.offset_ticks as i64;
        self.sources()
            .map(move |s| (s.id, s.start.saturating_add(hidden) as u64))
    }

    fn lanes(&self) -> Vec<MidiSource> {
        self.sources().collect()
    }

    fn move_to(&mut self, start: u64, _: &TempoMap) {
        self.start_tick = start;
    }

    fn moved_by(
        (saved, old): &WithTakes<'_, Self>,
        (now, new): &WithTakes<'_, Self>,
        _: &TempoMap,
    ) -> Option<i64> {
        let moved = now.content_start() - saved.content_start();
        old.iter()
            .flat_map(|old| {
                new.iter()
                    .filter(|new| new.id == old.id)
                    .map(move |new| moved - (new.start - old.start))
            })
            .min_by_key(|by| by.abs())
    }

    fn with_newer_takes(
        clip: &Self,
        now: &[&Self],
        _: &TempoMap,
        allocate: &mut impl FnMut() -> u64,
    ) -> Vec<Self> {
        let known: HashSet<u64> = clip.sources().map(|s| s.id).collect();
        // A loop has room for one repetition of a take.
        let shown = if clip.looped {
            clip.loop_cycle_ticks().min(clip.length_ticks)
        } else {
            clip.length_ticks
        };
        let range = clip.start_tick..clip.start_tick.saturating_add(shown);
        let mut newer = joined_midi_takes(now.iter().copied(), range, &known, allocate);
        newer.retain(|t| !t.take.notes.is_empty() || !t.take.control_events.is_empty());
        newer.sort_by_key(|t| t.source.id);
        let mut clip = clip.clone();
        if !newer.is_empty() {
            clip.add_takes(newer);
        }
        vec![clip]
    }
}

impl Clip {
    /// Offers `takes`, cut to this clip, after its own.
    fn add_takes(&mut self, takes: Vec<JoinedTake>) {
        if self.takes.is_empty() {
            self.sources = vec![self.source(0)];
            self.takes.push(MidiTake {
                name: "Take 1".to_owned(),
                notes: self.notes.clone(),
                control_events: self.control_events.clone(),
            });
            self.active_take = 0;
        }
        self.sources.resize(self.takes.len(), MidiSource::default());
        for JoinedTake { source, take } in takes {
            self.sources.push(MidiSource {
                start: source.start - self.offset_ticks as i64,
                ..source
            });
            self.takes.push(take);
        }
        rename_doubles(&mut self.takes);
    }
}

impl Clip {
    /// Whether `pieces` are this clip, cut in two or more and otherwise as it
    /// was.
    fn only_cut_into(&self, pieces: &[&Self]) -> bool {
        let mut pieces = pieces.to_vec();
        pieces.sort_by_key(|c| c.start_tick);
        // Where in the song the recording would start.
        let zero = |c: &Self| c.content_start() - c.source(0).start;
        let (Some(first), Some(last)) = (pieces.first(), pieces.last()) else {
            return false;
        };
        pieces.len() > 1
            && (first.start(), last.end()) == (self.start(), self.end())
            && pieces.windows(2).all(|p| p[0].end() == p[1].start())
            && (pieces.iter()).all(|c| !c.looped && c.takes.is_empty() && zero(c) == zero(self))
            && !self.looped
            && {
                let (played, own) = (
                    Played::of(pieces.iter().copied()),
                    Played::of(std::iter::once(self)),
                );
                played.has_all_of(&own) && own.has_all_of(&played)
            }
    }
}

/// Gives a take whose name another one already has the number of its lane.
pub(in crate::model) fn rename_doubles(takes: &mut [MidiTake]) {
    for index in 1..takes.len() {
        if takes[..index].iter().any(|t| t.name == takes[index].name) {
            takes[index].name = format!("Take {}", index + 1);
        }
    }
}

/// A take put together from the clips it was cut into.
pub(in crate::model) struct JoinedTake {
    /// Its start is that of the range it was joined for.
    pub source: MidiSource,
    pub take: MidiTake,
}

/// Every take that `clips` offer within `range` of the song, except those in
/// `known`, as if it had never been cut: a note held through a cut is one
/// note again. Times count from the start of the range. Takes come in the
/// order of the lanes, first clip first.
pub(in crate::model) fn joined_midi_takes<'a>(
    clips: impl IntoIterator<Item = &'a Clip>,
    range: std::ops::Range<u64>,
    known: &HashSet<u64>,
    allocate: &mut impl FnMut() -> u64,
) -> Vec<JoinedTake> {
    let mut clips: Vec<&Clip> = clips
        .into_iter()
        .filter(|c| c.start() < range.end && range.start < c.end())
        .collect();
    clips.sort_by_key(|c| c.start_tick);
    // Each with the tick it is known up to.
    let mut joined: Vec<(u64, JoinedTake)> = Vec::new();
    for clip in clips {
        let unrolled = clip.looped.then(|| {
            let mut clip = clip.clone();
            clip.materialize_loop(allocate);
            clip
        });
        let clip = unrolled.as_ref().unwrap_or(clip);
        for index in 0..clip.takes.len().max(1) {
            let source = clip.source(index);
            if source.id == 0 || known.contains(&source.id) {
                continue;
            }
            let at = joined
                .iter()
                .position(|(_, t)| t.source.id == source.id)
                .unwrap_or_else(|| {
                    joined.push((
                        0,
                        JoinedTake {
                            source: MidiSource {
                                start: range.start as i64 - (clip.content_start() - source.start),
                                ..source
                            },
                            take: MidiTake {
                                name: clip
                                    .takes
                                    .get(index)
                                    .map_or_else(|| "Take 1".to_owned(), |t| t.name.clone()),
                                ..MidiTake::default()
                            },
                        },
                    ));
                    joined.len() - 1
                });
            let (known_to, JoinedTake { take, .. }) = &mut joined[at];
            let from = clip.start().max(range.start).max(*known_to);
            let to = clip.end().min(range.end);
            if from >= to {
                continue;
            }
            let (notes, all_points) = clip.take_events(index);
            let local = from - clip.start()..to - clip.start();
            let shift = from - range.start;
            let mut notes = Project::notes_in_range(notes, local.start, local.end);
            let mut points = Project::controls_in_range(all_points, local.start, local.end);
            // A pedal held or a bend from before the cut still counts.
            carry_at_split(
                None,
                clip,
                all_points,
                local.start,
                &notes,
                &mut points,
                allocate,
            );
            if *known_to == from {
                // Undo what the cut added.
                notes.retain(|next| {
                    let held = take.notes.iter_mut().find(|n| {
                        next.start_tick == 0
                            && n.end_tick() == shift
                            && (n.pitch, n.velocity, n.channel)
                                == (next.pitch, next.velocity, next.channel)
                    });
                    match held {
                        Some(held) => {
                            held.duration_ticks += next.duration_ticks;
                            false
                        }
                        None => true,
                    }
                });
                points.retain(|p| p.tick != 0 || !repeats_state(&take.control_events, p, shift));
            }
            take.notes.extend(notes.into_iter().map(|n| MidiNote {
                start_tick: n.start_tick + shift,
                ..n
            }));
            take.control_events
                .extend(points.into_iter().map(|p| MidiControlPoint {
                    tick: p.tick + shift,
                    ..p
                }));
            *known_to = to;
        }
    }
    joined.into_iter().map(|(_, take)| take).collect()
}

/// Whether `point`, at `tick` among `points`, sets a pedal, bend or the like
/// to what it is already. Cutting a clip adds such points.
fn repeats_state(points: &[MidiControlPoint], point: &MidiControlPoint, tick: u64) -> bool {
    neutral(point.kind).is_some_and(|neutral| {
        let state = points
            .iter()
            .filter(|p| p.kind == point.kind && p.channel == point.channel && p.tick <= tick)
            .max_by_key(|p| p.tick)
            .map_or(neutral, |p| p.value);
        state == point.value
    })
}

/// A note as it is heard: start, length, pitch, velocity and channel.
type HeardNote = (u64, u64, u8, u8, u8);
/// A controller change that makes a difference.
type HeardPoint = (u64, u8, MidiControlKind, i16);

fn heard<'a>(
    clips: impl Iterator<Item = &'a Clip>,
    channel: u8,
) -> (Vec<HeardNote>, Vec<HeardPoint>) {
    let (mut notes, mut points) = (Vec::new(), Vec::new());
    for clip in clips.filter(|c| !c.muted) {
        notes.extend(
            clip.note_occurrences_in(0, clip.length_ticks)
                .map(|(note, start, until)| {
                    (
                        clip.start_tick.saturating_add(start),
                        until - start,
                        note.pitch,
                        note.velocity,
                        note.channel.unwrap_or(channel),
                    )
                }),
        );
        let length = clip.loop_materialized_length();
        let cycle = if clip.looped {
            clip.loop_cycle_ticks()
        } else {
            length.max(1)
        };
        for base in (0..length).step_by(usize::try_from(cycle).unwrap_or(usize::MAX)) {
            points.extend(
                clip.control_events
                    .iter()
                    .filter(|p| p.tick < cycle && base + p.tick < length)
                    .map(|p| MidiControlPoint {
                        tick: clip.start_tick.saturating_add(base + p.tick),
                        channel: Some(p.channel.unwrap_or(channel)),
                        ..*p
                    }),
            );
        }
    }
    notes.sort_unstable();
    points.sort_by_key(MidiControlPoint::dispatch_key);
    let mut state: HashMap<(u8, u16), i16> = HashMap::new();
    let points = points
        .into_iter()
        .map(|p| (p.tick, p.channel.unwrap_or(channel), p.kind, p.value))
        .filter(|&(_, channel, kind, value)| {
            let Some(neutral) = neutral(kind) else {
                return true;
            };
            let now = state.entry((channel, kind.order_key())).or_insert(neutral);
            std::mem::replace(now, value) != value
        })
        .collect();
    (notes, points)
}

/// Whether the clips on `track` play what `clips` would.
pub(super) fn same_notes(track: &Track, clips: &[Clip]) -> bool {
    // Nearly every clip is the same in both.
    fn differing<'a>(a: &'a [Clip], b: &[Clip]) -> Vec<&'a Clip> {
        let b: HashMap<u64, &Clip> = b.iter().map(|c| (c.id, c)).collect();
        a.iter()
            .filter(|c| b.get(&c.id).is_none_or(|other| other != c))
            .collect()
    }
    let channel = track.midi_output_channel;
    let (a, b) = (
        differing(&track.clips, clips),
        differing(clips, &track.clips),
    );
    heard(a.into_iter(), channel) == heard(b.into_iter(), channel)
}

/// Recording, pitch, velocity and channel of a note.
type NoteOf = (u64, u8, u8, Option<u8>);

/// Every note and controller of some clips, by the recording they belong to
/// and their place in it, however the recording was cut and moved.
#[derive(Default)]
struct Played {
    notes: HashMap<NoteOf, Vec<(i64, i64)>>,
    // The start of every note, and whether it had to be played there.
    // A positive slice boundary can start a fragment of an earlier note.
    attacks: HashMap<(NoteOf, i64), bool>,
    points: HashSet<(u64, i64, u16, Option<u8>, i16)>,
}

impl Played {
    fn of<'a>(clips: impl Iterator<Item = &'a Clip>) -> Self {
        let mut all = Self::default();
        for clip in clips {
            for index in 0..clip.takes.len().max(1) {
                let source = clip.source(index);
                let (notes, points) = clip.take_events(index);
                let none = (&[][..], &[][..]);
                let hidden = if index == clip.active_take {
                    (&clip.trimmed_notes[..], &clip.trimmed_control_events[..])
                } else {
                    clip.trimmed_takes
                        .get(index)
                        .map_or(none, |t| (&t.notes[..], &t.control_events[..]))
                };
                let shown_at = source.start + clip.offset_ticks as i64;
                for (at, notes) in [(shown_at, notes), (source.start, hidden.0)] {
                    for n in notes {
                        let start = at + n.start_tick as i64;
                        let key = (source.id, n.pitch, n.velocity, n.channel);
                        let explicit = start != shown_at || shown_at <= 0;
                        *all.attacks.entry((key, start)).or_default() |= explicit;
                        all.notes
                            .entry(key)
                            .or_default()
                            .push((start, start + n.duration_ticks as i64));
                    }
                }
                for (at, points) in [(shown_at, points), (source.start, hidden.1)] {
                    // Cutting a clip adds points at its very start.
                    let cut = at == shown_at && at > 0;
                    all.points
                        .extend(points.iter().filter(|p| !(cut && p.tick == 0)).map(|p| {
                            let tick = at + p.tick as i64;
                            (source.id, tick, p.kind.order_key(), p.channel, p.value)
                        }));
                }
            }
        }
        // A note that was cut is as good as whole.
        for spans in all.notes.values_mut() {
            spans.sort_unstable();
            spans.dedup_by(|next, last| {
                let joins = next.0 <= last.1;
                if joins {
                    last.1 = last.1.max(next.1);
                }
                joins
            });
        }
        all
    }

    fn has_all_of(&self, other: &Self) -> bool {
        other.notes.iter().all(|(key, spans)| {
            self.notes.get(key).is_some_and(|known| {
                spans
                    .iter()
                    .all(|&(a, b)| known.iter().any(|&(from, to)| from <= a && b <= to))
            })
        }) && other
            .attacks
            .iter()
            .all(|(at, &explicit)| !explicit || self.attacks.contains_key(at))
            && other.points.iter().all(|p| self.points.contains(p))
    }
}

impl Project {
    /// Gives takes recorded by OverDAW 1.4 and earlier an identity. Clips
    /// that were cut from one recording get the same.
    pub(in crate::model) fn name_midi_recordings(&mut self, tracks: &[u64]) {
        let mut next_id = self.next_id.max(1);
        for &track in tracks {
            let unnamed = |c: &Clip| (0..c.takes.len()).any(|i| c.source(i).id == 0);
            if !self
                .track(track)
                .is_some_and(|t| t.clips.iter().any(unnamed))
            {
                continue;
            }
            let Some(row) = self.track_mut(track) else {
                continue;
            };
            let mut order: Vec<usize> = (0..row.clips.len()).collect();
            order.sort_by_key(|&i| row.clips[i].start_tick);
            // Take name and place, where the clip before ended, and its ID.
            struct Named {
                index: usize,
                name: String,
                takes: usize,
                zero: i64,
                end: u64,
                id: u64,
            }
            let mut named: Vec<Named> = Vec::new();
            for at in order {
                let clip = &mut row.clips[at];
                if !unnamed(clip) {
                    continue;
                }
                clip.sources.resize(clip.takes.len(), MidiSource::default());
                let (start, takes) = (clip.start_tick, clip.takes.len());
                let content = clip.content_start();
                for index in 0..takes {
                    if clip.sources[index].id != 0 {
                        continue;
                    }
                    let name = clip.takes[index].name.clone();
                    let zero = content - clip.sources[index].start;
                    let known = named.iter().rev().find(|n| {
                        n.index == index
                            && n.name == name
                            && n.takes == takes
                            && (n.zero == zero || n.end == start)
                    });
                    let (id, zero) = known.map_or_else(
                        || {
                            next_id = next_id.saturating_add(1);
                            (next_id - 1, zero)
                        },
                        |n| (n.id, n.zero),
                    );
                    clip.sources[index] = MidiSource {
                        id,
                        start: content - zero,
                    };
                    named.push(Named {
                        index,
                        name,
                        takes,
                        zero,
                        end: start.saturating_add(clip.length_ticks),
                        id,
                    });
                }
            }
        }
        self.next_id = next_id;
    }

    /// The MIDI clips of a version of `track` as it plays now, and how they
    /// are linked.
    pub(super) fn version_midi_of(
        &self,
        track: &Track,
        except: Option<u64>,
    ) -> (Vec<Clip>, Vec<PhraseLink>) {
        let mut clips: Vec<Clip> = track
            .clips
            .iter()
            .filter(|c| Some(c.id) != except && c.pattern.is_none())
            .cloned()
            .collect();
        clips.sort_by_key(|c| c.start_tick);
        for clip in &mut clips {
            if clip.takes.is_empty() {
                clip.sources = vec![clip.source(0)];
            }
            if let Some(take) = clip.takes.get_mut(clip.active_take) {
                take.notes.clone_from(&clip.notes);
                take.control_events.clone_from(&clip.control_events);
            }
        }
        let phrases = self
            .phrase_links
            .iter()
            .filter(|l| l.clips.len() > 1)
            .map(|link| PhraseLink {
                id: link.id,
                clips: (link.clips.iter().copied())
                    .filter(|&id| clips.iter().any(|c| c.id == id))
                    .collect(),
            })
            .filter(|link| !link.clips.is_empty())
            .collect();
        (clips, phrases)
    }

    pub(super) fn lay_out_midi(
        &self,
        track: &Track,
        version: &TakeVersion,
        lanes: bool,
        next_id: &mut u64,
    ) -> Result<Layout<Clip>, Vec<MissingPart>> {
        // Steps are a layer of their own.
        let mut stays: HashMap<u64, Option<bool>> = track
            .clips
            .iter()
            .filter(|c| c.pattern.is_some())
            .map(|c| (c.id, None))
            .collect();
        // Recordings that are a choice, here or in the version.
        let chosen: HashSet<u64> = (track.clips.iter())
            .chain(version.midi.iter())
            .filter(|c| c.has_choice())
            .flat_map(VersionClip::recordings)
            .collect();
        let saved_ids: HashSet<u64> = version.midi.iter().map(|c| c.id).collect();
        let mut saved = Vec::new();
        let mut gone = Vec::new();
        for clip in &version.midi {
            let recording = clip.recordings().next();
            if clip.has_choice() || recording.is_some_and(|r| chosen.contains(&r)) {
                saved.push(clip.clone());
                continue;
            }
            // One take then and now: it stays as it is.
            let now: Vec<&Clip> = (track.clips.iter())
                .filter(|c| c.recordings().next() == recording)
                .collect();
            if now.is_empty() {
                gone.push(clip);
                continue;
            }
            let same: Vec<&Clip> = (now.into_iter())
                .filter(|now| {
                    now.id == clip.id || !saved_ids.contains(&now.id) && overlaps(*now, clip)
                })
                .collect();
            if clip.only_cut_into(&same) {
                // A cut strikes a held note again, so it comes back whole.
                saved.push(clip.clone());
                continue;
            }
            for now in same {
                stays.entry(now.id).or_insert(Some(clip.muted));
            }
        }
        for clip in gone {
            // Joined into one that stays, or deleted.
            let joined = track
                .clips
                .iter()
                .any(|c| stays.contains_key(&c.id) && c.pattern.is_none() && overlaps(c, clip));
            if !joined {
                saved.push(clip.clone());
            }
        }
        saved.sort_by_key(|c| c.start_tick);
        self.lay_out(track, &saved, &stays, |_| None, lanes, next_id)
    }

    /// Whether `switched` no longer has notes of `tracks`, on them or in a
    /// version: an overdub, or an edit in the piano roll.
    pub(super) fn loses_notes(&self, switched: &Self, tracks: &[u64]) -> bool {
        tracks.iter().any(|&t| {
            let (Some(was), Some(is)) = (self.track(t), switched.track(t)) else {
                return false;
            };
            let same: HashMap<u64, &Clip> = is.clips.iter().map(|c| (c.id, c)).collect();
            let mut changed = (was.clips.iter())
                .filter(|c| same.get(&c.id) != Some(c))
                .peekable();
            changed.peek().is_some()
                && !Played::of(is.clips.iter().chain(is.version_midi()))
                    .has_all_of(&Played::of(changed))
        })
    }

    /// Keeps what plays as a version before a switch to `id` and returns its
    /// name.
    pub(super) fn keep_before_switch(
        &mut self,
        track: u64,
        tracks: &[u64],
        id: u64,
    ) -> Result<String, TakeVersionError> {
        let of = |id: u64| {
            self.track(track)
                .and_then(|t| t.take_versions.get(id))
                .map_or("", |v| v.name.as_str())
        };
        let base = match self.playing_take_version(track) {
            Some((playing, _)) => format!("{} edited", shortened(of(playing))),
            None => format!("Before {}", shortened(of(id))),
        };
        let name = std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base} ({n})")))
            .find(|name| {
                !tracks
                    .iter()
                    .filter_map(|&t| self.track(t))
                    .any(|t| t.take_versions.has_name(name))
            })
            .unwrap_or_default();
        self.save_take_version_except(track, &name, None, false)
            .map_err(|reason| {
                if reason == FULL {
                    UNSAVED_AND_FULL
                } else {
                    reason
                }
            })?;
        Ok(name)
    }

    /// Puts the MIDI clips of a switch to version `id` on `track`, with IDs
    /// of their own and linked as they were. `before` is the song before.
    pub(super) fn put_back_midi(
        &mut self,
        before: &Self,
        track: u64,
        id: u64,
        layout: Layout<Clip>,
    ) -> SwitchedVersion {
        let restored: HashSet<u64> = layout.pieces.iter().flatten().copied().collect();
        if let Some(row) = self.track_mut(track)
            && row.clips != layout.clips
        {
            row.clips = layout.clips;
        }
        if restored.is_empty() {
            return layout.outcome;
        }
        // Notes of a version may still be on the track, in a later take.
        let mut seen: HashSet<u64> = self
            .tracks
            .iter()
            .flat_map(|t| t.clips.iter().map(move |c| (t.id, c)))
            .filter(|(t, c)| *t != track || !restored.contains(&c.id))
            .flat_map(|(_, c)| c.ids())
            .collect();
        let mut next_id = self.next_id.max(1);
        if let Some(row) = self.track_mut(track) {
            for clip in row.clips.iter_mut().filter(|c| restored.contains(&c.id)) {
                if clip.ids().skip(1).any(|id| seen.contains(&id)) {
                    clip.remap_event_ids(|id| {
                        if seen.contains(&id) {
                            next_id = next_id.saturating_add(1);
                            next_id - 1
                        } else {
                            id
                        }
                    });
                }
                seen.extend(clip.ids());
            }
        }
        self.next_id = next_id;
        let placed: HashMap<u64, (u64, &Clip)> = layout
            .placed
            .iter()
            .zip(&layout.pieces)
            .filter_map(|(clip, pieces)| Some((clip.id, (*pieces.first()?, clip))))
            .collect();
        let phrases = self
            .track(track)
            .and_then(|t| t.take_versions.get(id))
            .map(|v| v.phrases.clone())
            .unwrap_or_default();
        for link in phrases {
            let copies: Vec<(u64, &Clip)> = link
                .clips
                .iter()
                .filter_map(|c| placed.get(c).copied())
                .collect();
            self.relink(before, track, link.id, &copies, &restored);
        }
        self.part_differing(before, track, &restored);
        layout.outcome
    }

    /// Clips that a version brought back and that were linked since stay
    /// linked only where they play the same in it.
    fn part_differing(&mut self, before: &Self, track: u64, restored: &HashSet<u64>) {
        let mut apart: HashSet<u64> = HashSet::new();
        for link in self.phrase_links.iter() {
            let ours: Vec<&Clip> = (link.clips.iter())
                .filter(|c| restored.contains(c))
                .filter_map(|&c| self.clip(track, c))
                .collect();
            let as_before = |c: &&&Clip| {
                before
                    .clip(track, c.id)
                    .is_some_and(|old| old.same_phrase(c))
            };
            let Some(lead) = ours.iter().find(as_before).or(ours.first()) else {
                continue;
            };
            apart.extend(ours.iter().filter(|c| !c.same_phrase(lead)).map(|c| c.id));
        }
        if !apart.is_empty() {
            for link in self.phrase_links.iter_mut() {
                link.clips.retain(|c| !apart.contains(c));
            }
        }
    }

    /// Links `copies` on `track` again, each with the clip it was in the
    /// version, as phrase `id`. Copies that are still linked follow, but not
    /// other clips that the version brought back, all in `restored`.
    fn relink(
        &mut self,
        before: &Self,
        track: u64,
        id: u64,
        copies: &[(u64, &Clip)],
        restored: &HashSet<u64>,
    ) {
        let Some(&(first, phrase)) = copies.first() else {
            return;
        };
        let ours: Vec<u64> = copies
            .iter()
            .filter(|(_, c)| c.same_phrase(phrase))
            .map(|(clip, _)| *clip)
            .collect();
        // Takes are part of the phrase, so every copy offers the newer ones.
        let Some(mut lead) = self.clip(track, first).cloned() else {
            return;
        };
        for copy in ours[1..].iter().filter_map(|&c| self.clip(track, c)) {
            let known: HashSet<u64> = lead.recordings().collect();
            for (index, take) in copy.takes.iter().enumerate() {
                let source = copy.source(index);
                if source.id != 0 && !known.contains(&source.id) {
                    lead.sources.resize(lead.takes.len(), MidiSource::default());
                    if lead.takes.is_empty() {
                        lead.add_takes(Vec::new());
                    }
                    lead.sources.push(source);
                    lead.takes.push(take.clone());
                }
            }
        }
        rename_doubles(&mut lead.takes);

        // The copies that are linked now, and what they play.
        let others: Vec<u64> = self
            .phrase_links
            .iter()
            .find(|l| l.id == id)
            .map(|l| &l.clips[..])
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|c| !restored.contains(c))
            .collect();
        let linked_now = ours
            .iter()
            .filter(|&&c| before.phrase_of(c) == Some(id))
            .find_map(|&c| before.clip(track, c));
        let played = linked_now.unwrap_or(phrase).clone();
        let following: Vec<u64> = others
            .iter()
            .copied()
            .filter(|&c| {
                self.tracks.iter().any(|t| {
                    !t.is_frozen() && t.clips.iter().any(|x| x.id == c && x.same_phrase(&played))
                })
            })
            .collect();
        let link = if !following.is_empty() || linked_now.is_some() {
            id
        } else if ours.len() < 2 {
            return;
        } else if others.is_empty() {
            id
        } else {
            self.allocate_id()
        };

        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            next_id = next_id.saturating_add(1);
            next_id - 1
        };
        if let Some(row) = self.track_mut(track) {
            for &copy in &ours {
                let Some(clip) = row.clips.iter_mut().find(|c| c.id == copy) else {
                    continue;
                };
                if clip.takes.len() == lead.takes.len() {
                    continue;
                }
                let own: HashSet<u64> = clip.ids().collect();
                clip.takes.clone_from(&lead.takes);
                clip.sources.clone_from(&lead.sources);
                clip.active_take = lead.active_take;
                if let Some(take) = clip.takes.get_mut(clip.active_take) {
                    take.notes.clone_from(&clip.notes);
                    take.control_events.clone_from(&clip.control_events);
                }
                clip.remap_event_ids(|id| if own.contains(&id) { id } else { allocate() });
            }
        }
        self.next_id = next_id;
        let lead = self.clip(track, first);
        // Linked since, but in the version they play something else.
        let apart: HashSet<u64> = restored
            .iter()
            .copied()
            .filter(|&c| {
                !(self.clip(track, c).zip(lead)).is_some_and(|(clip, lead)| clip.same_phrase(lead))
            })
            .collect();
        let links = &mut *self.phrase_links;
        for l in links.iter_mut() {
            l.clips
                .retain(|c| !ours.contains(c) && !(l.id == link && apart.contains(c)));
        }
        match links.iter_mut().find(|l| l.id == link) {
            Some(l) => l.clips.extend(&ours),
            None => links.push(PhraseLink {
                id: link,
                clips: ours.clone(),
            }),
        }
        links.retain(|l| !l.clips.is_empty());

        let Some(lead) = self.clip(track, first).cloned() else {
            return;
        };
        for copy in following {
            let place = self
                .tracks
                .iter()
                .enumerate()
                .find_map(|(row, t)| Some((row, t.clips.iter().position(|c| c.id == copy)?)));
            if let Some(place) = place {
                self.take_over_phrase(place, &lead, &played);
            }
        }
    }
}

/// A version name with room for a word more.
fn shortened(name: &str) -> String {
    name.chars().take(MAX_VERSION_NAME_CHARS - 16).collect()
}
