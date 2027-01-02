//! Saved versions of a track's take choices ("A", "B"...), to switch between
//! while more takes are recorded.
//!
//! A version is a copy of the track's clips as they sounded when it was
//! saved: which take plays where, with its edges. For audio that includes
//! fades, level, pitch and warp, for MIDI the notes and controllers. Clips
//! are matched by the recording they play and where it sits in the song,
//! never by take number, name or clip ID, so later recording, splitting and
//! re-choosing cannot make a version point at the wrong take.
//!
//! What follows the song and what belongs to the version:
//! - Tempo changes and inserted, deleted or moved sections change the saved
//!   clips as they change the clips on the track.
//! - A take that was dragged elsewhere as a whole, or by whole bars, takes
//!   its versions along. Smaller nudges are part of the version's timing.
//! - Everything else comes back exactly as saved.
//!
//! Switching never drops a recording. Takes recorded since a version was
//! saved are offered on its clips too, clips added since in empty places
//! stay, and switching is all or nothing. What is special about MIDI, like
//! written parts, overdubs and linked phrases, is explained in `midi`.

use super::*;
use std::collections::{BTreeMap, HashMap};

mod audio;
mod midi;

pub(super) use midi::{JoinedTake, joined_midi_takes, rename_doubles};

/// Most versions one track keeps.
pub const MAX_TAKE_VERSIONS: usize = 32;
const MAX_VERSION_CLIPS: usize = 4_096;
const MAX_VERSION_NAME_CHARS: usize = 60;
const BEAT: i64 = PPQ as i64;
/// Two passes of one file this close together are one take, slipped.
const SAME_TAKE_SECS: f64 = 0.25;
/// Two places in a file this close together are the same place.
const SAME_PLACE_SECS: f64 = 5.0e-4;

/// The versions of one track, and the one last saved or switched to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TakeVersions {
    pub saved: Vec<TakeVersion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playing: Option<u64>,
    /// Recordings the playing version does not have, muted by switching to
    /// it. They are heard again wherever the next version leaves room.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub muted_by_switch: Vec<u64>,
}

/// Linked microphone tracks each hold their own clips under a shared `id`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TakeVersion {
    pub id: u64,
    pub name: String,
    /// The audio clips.
    #[serde(default)]
    pub clips: Vec<AudioClip>,
    /// The MIDI clips, step patterns left out.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "midi::compact"
    )]
    pub midi: Vec<Clip>,
    /// Which of `midi` were linked phrases, by the IDs of their links.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phrases: Vec<PhraseLink>,
}

impl TakeVersions {
    pub(super) fn is_empty(versions: &Shared<Self>) -> bool {
        versions.saved.is_empty()
    }

    #[must_use]
    pub fn get(&self, id: u64) -> Option<&TakeVersion> {
        self.saved.iter().find(|v| v.id == id)
    }

    fn has_name(&self, name: &str) -> bool {
        self.saved.iter().any(|v| v.name == name)
    }

    /// Drops what cannot be used after loading or a time edit.
    pub(super) fn tidy(&mut self) {
        self.saved.truncate(MAX_TAKE_VERSIONS);
        self.saved.retain(|v| {
            (!v.clips.is_empty() || !v.midi.is_empty())
                && v.clips.len() <= MAX_VERSION_CLIPS
                && v.midi.len() <= MAX_VERSION_CLIPS
        });
        for version in &mut self.saved {
            version.name = version.name.chars().take(MAX_VERSION_NAME_CHARS).collect();
            let midi = &version.midi;
            for link in &mut version.phrases {
                link.clips.retain(|id| midi.iter().any(|c| c.id == *id));
            }
            version.phrases.retain(|link| !link.clips.is_empty());
        }
        self.playing = self.playing.filter(|&id| self.get(id).is_some());
    }
}

/// Part of a version that cannot come back, in song ticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingPart {
    pub start: u64,
    pub end: u64,
    pub reason: MissingReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingReason {
    /// The recording is not where the project expects it.
    File(String),
    /// Its clip was moved to the track with this name.
    OtherTrack(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeVersionError {
    Refused(&'static str),
    /// Nothing was changed, because these parts cannot come back.
    Missing(Vec<MissingPart>),
}

impl From<&'static str> for TakeVersionError {
    fn from(reason: &'static str) -> Self {
        Self::Refused(reason)
    }
}

/// What switching did beyond choosing takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitchedVersion {
    /// Spans whose clips had been deleted and are back.
    pub brought_back: Vec<(u64, u64)>,
    /// Newer recordings over this version, muted in place.
    pub muted: usize,
    /// The version made of what played before, because some of its notes
    /// were in no other version.
    pub kept: Option<String>,
}

const NO_TAKES: &str = "Versions need a clip with two or more takes on this track";
const FROZEN: &str = "Unfreeze the track to save or switch versions";
const UNALIGNED: &str = "The linked tracks no longer line up. Match their takes or set Edit group to Off, then try again";
const FULL: &str = "A track keeps up to 32 versions. Delete one first";

/// What a version needs to know about a clip to put it back. The rules are
/// the same for audio and MIDI; only how a take is recognised differs.
trait VersionClip: Clone {
    /// Names one recording among those on a track.
    type Recording<'a>: Copy + Eq + std::hash::Hash
    where
        Self: 'a;
    type Take;
    /// Whether [`Self::with_newer_takes`] finds room for every recording.
    const LANES_HOLD_ALL: bool;

    fn on(track: &Track) -> &[Self];
    fn id(&self) -> u64;
    fn set_id(&mut self, id: u64);
    fn start(&self) -> u64;
    fn length(&self) -> u64;
    fn muted(&self) -> bool;
    fn set_muted(&mut self, muted: bool);
    /// Whether it offers two or more takes.
    fn has_choice(&self) -> bool;
    /// The length of one repetition of a loop.
    fn cycle(&self) -> Option<u64>;
    /// The recording that plays, then every one in its take lanes.
    fn recordings(&self) -> impl Iterator<Item = Self::Recording<'_>>;
    /// Where in each recording it starts. This tells separate placements of
    /// the same recorded material apart from pieces of one.
    fn starts(&self) -> impl Iterator<Item = (Self::Recording<'_>, u64)>;
    fn lanes(&self) -> Vec<Self::Take>;
    fn move_to(&mut self, start: u64, tempo: &TempoMap);
    /// How far `now` sits from where its recording was in `saved`, in ticks.
    fn moved_by(
        saved: &WithTakes<'_, Self>,
        now: &WithTakes<'_, Self>,
        tempo: &TempoMap,
    ) -> Option<i64>;
    /// A version's clip offering every take the clips under it have now.
    fn with_newer_takes(
        clip: &Self,
        now: &[&Self],
        tempo: &TempoMap,
        allocate: &mut impl FnMut() -> u64,
    ) -> Vec<Self>;

    fn end(&self) -> u64 {
        self.start().saturating_add(self.length())
    }
}

/// The takes `clip` offers, moved to start at song tick `at`. Empty where a
/// loop or a stretch makes that ambiguous; a take that starts later is left
/// out.
fn takes_at(clip: &AudioClip, at: u64, tempo: &TempoMap) -> Vec<AudioTake> {
    let mut takes = clip.stored_takes();
    if clip.looped {
        let phase = at.abs_diff(clip.start_tick) % clip.loop_cycle_ticks().max(1);
        if phase != 0 {
            takes.clear();
        }
        return takes;
    }
    let Some((mapped, plain)) = cut_at(clip, at, tempo) else {
        return Vec::new();
    };
    takes.retain_mut(|take| {
        take.offset_secs += if take.file_path == clip.file_path {
            mapped
        } else {
            plain
        };
        let keep = take.offset_secs > -SAME_PLACE_SECS;
        take.offset_secs = take.offset_secs.max(0.0);
        keep
    });
    takes
}

/// How much further into its file a take of `clip` starts when the clip is cut
/// at song tick `at`: for takes in the file that plays, and for the others.
/// `None` where a loop or a stretch makes that ambiguous.
fn cut_at(clip: &AudioClip, at: u64, tempo: &TempoMap) -> Option<(f64, f64)> {
    let stretched = clip.follow_tempo || !clip.warp_markers.is_empty();
    if clip.looped || stretched && !(clip.start_tick..clip.end_tick()).contains(&at) {
        return None;
    }
    // A later take on a restored piece must start at the same physical source
    // cursor as an ordinary split. On a repitched pass this is not wall time.
    let delta = |mapping: &AudioClip| {
        let nominal = mapping.source_secs_at_tick(at, tempo);
        mapping.edit_source_origin(at, tempo, nominal) - mapping.offset_secs
    };
    let mapped = delta(clip);
    let plain = clip
        .mapping_for_other_takes()
        .as_ref()
        .map_or(mapped, delta);
    Some((mapped, plain))
}

/// A clip and the takes it offers.
type WithTakes<'a, C> = (&'a C, Vec<<C as VersionClip>::Take>);

fn with_takes<C: VersionClip>(clip: &C) -> WithTakes<'_, C> {
    (clip, clip.lanes())
}

fn overlaps<C: VersionClip>(a: &C, b: &C) -> bool {
    a.start() < b.end() && b.start() < a.end()
}

fn overlap_ticks<C: VersionClip>(a: &C, b: &C) -> u64 {
    a.end()
        .min(b.end())
        .saturating_sub(a.start().max(b.start()))
}

fn shares_recording<C: VersionClip>(a: &C, b: &C) -> bool {
    a.recordings()
        .any(|recording| b.recordings().any(|other| other == recording))
}

/// When the original is still in place, another copy outside the entire
/// version is neither a nudged original nor the lead-in of a new take.
fn outside_copies<C: VersionClip>(placed: &[C], now: &[C]) -> HashSet<u64> {
    let saved_by_id: BTreeMap<_, _> = placed.iter().map(|p| (p.id(), p)).collect();
    // Each with where it is, and how far off a copy must be at least.
    let mut anchored: Vec<(C::Recording<'_>, u64, u64, u64)> = Vec::new();
    for clip in now {
        // The original, or another take that plays in its place now. A piece
        // less than a beat from that may be what was left of it.
        let original = saved_by_id.get(&clip.id()).map(|&saved| (saved, 0));
        let in_place = placed.iter().filter(|p| overlaps(*p, clip));
        for (saved, apart) in original
            .into_iter()
            .chain(in_place.map(|p| (p, BEAT as u64)))
            .filter(|(saved, _)| saved.start() == clip.start())
        {
            anchored.extend(
                (saved
                    .starts()
                    .filter(|s| clip.starts().any(|now| now == *s)))
                .map(|(recording, from)| (recording, from, clip.start(), apart)),
            );
        }
    }
    now.iter()
        .filter(|c| {
            !saved_by_id.contains_key(&c.id())
                && c.starts().any(|start| {
                    anchored.iter().any(|&(recording, from, at, apart)| {
                        (recording, from) == start && at.abs_diff(c.start()) >= apart
                    })
                })
                && !placed.iter().any(|p| overlaps(p, c))
        })
        .map(VersionClip::id)
        .collect()
}

/// A track after switching to a version.
struct Plan {
    audio: Layout<AudioClip>,
    midi: Layout<Clip>,
    next_id: u64,
}

/// The clips of one kind on a track after switching to a version.
struct Layout<C> {
    clips: Vec<C>,
    /// The version's own clips, where they belong now.
    placed: Vec<C>,
    /// What became of each of `placed`: the IDs of its pieces in `clips`.
    pieces: Vec<Vec<u64>>,
    outcome: SwitchedVersion,
    muted_by_switch: Vec<u64>,
}

impl Project {
    fn version_tracks(&self, track: u64) -> Result<Vec<u64>, &'static str> {
        let source = self.track(track).ok_or("Missing track")?;
        // Edit groups link audio. A track of MIDI alone has its own versions.
        let midi_only = |t: &Track| t.audio_clips.is_empty() && !t.clips.is_empty();
        let grouped = source.edit_group != 0 && !midi_only(source);
        let group: Vec<&Shared<Track>> = self
            .tracks
            .iter()
            .filter(|t| {
                t.id == track || grouped && t.edit_group == source.edit_group && !midi_only(t)
            })
            .collect();
        if group.iter().any(|t| t.is_frozen()) {
            return Err(FROZEN);
        }
        Ok(group.iter().map(|t| t.id).collect())
    }

    /// Whether `track` has takes a version could keep.
    #[must_use]
    pub fn can_save_take_version(&self, track: u64) -> bool {
        self.version_tracks(track).is_ok() && self.track(track).is_some_and(|t| t.has_take_choice())
    }

    /// The next free letter: A to Z, then "Version 27" and on.
    #[must_use]
    pub fn next_take_version_name(&self, track: u64) -> String {
        let tracks = self.version_tracks(track).unwrap_or_else(|_| vec![track]);
        let used = |name: &str| {
            tracks
                .iter()
                .filter_map(|&t| self.track(t))
                .any(|t| t.take_versions.has_name(name))
        };
        (b'A'..=b'Z')
            .map(|letter| char::from(letter).to_string())
            .chain((27..).map(|n| format!("Version {n}")))
            .find(|name| !used(name))
            .unwrap_or_default()
    }

    /// Saves what the takes on `track` (and its linked tracks) play now.
    pub fn save_take_version(&mut self, track: u64, name: &str) -> Result<u64, &'static str> {
        self.save_take_version_except(track, name, None, true)
    }

    /// Leaves out the clip `except`, just recorded. `chosen` asks for takes to
    /// choose from, as a version saved by hand must have.
    fn save_take_version_except(
        &mut self,
        track: u64,
        name: &str,
        except: Option<u64>,
        chosen: bool,
    ) -> Result<u64, &'static str> {
        // Kept for a recording: the new take plays next, not this version.
        let plays = except.is_none();
        let name = checked_name(name)?;
        let tracks = self.version_tracks(track)?;
        for t in tracks.iter().filter_map(|&t| self.track(t)) {
            if t.take_versions.saved.len() >= MAX_TAKE_VERSIONS {
                return Err(FULL);
            }
            if t.take_versions.has_name(&name) {
                return Err("There is already a version with that name");
            }
        }
        self.name_midi_recordings(&tracks);
        let rows = self.version_contents(&tracks, except, chosen)?;
        let id = self.allocate_id();
        for (track, contents) in rows {
            if let Some(t) = self.track_mut(track) {
                t.take_versions.saved.push(TakeVersion {
                    id,
                    name: name.clone(),
                    ..contents
                });
                if plays {
                    t.take_versions.playing = Some(id);
                }
            }
        }
        Ok(id)
    }

    /// Replaces version `id` with what plays now.
    pub fn update_take_version(&mut self, track: u64, id: u64) -> Result<(), &'static str> {
        let tracks = self.version_tracks(track)?;
        if tracks
            .iter()
            .filter_map(|&t| self.track(t))
            .any(|t| t.take_versions.get(id).is_none())
        {
            return Err(UNALIGNED);
        }
        let rows = {
            let mut named = self.clone();
            named.name_midi_recordings(&tracks);
            let rows = named.version_contents(&tracks, None, true)?;
            *self = named;
            rows
        };
        for (track, contents) in rows {
            if let Some(t) = self.track_mut(track) {
                let versions = &mut *t.take_versions;
                if let Some(version) = versions.saved.iter_mut().find(|v| v.id == id) {
                    version.clips = contents.clips;
                    version.midi = contents.midi;
                    version.phrases = contents.phrases;
                }
                versions.playing = Some(id);
            }
        }
        Ok(())
    }

    /// What each of `tracks` plays now, as a version without ID and name.
    fn version_contents(
        &self,
        tracks: &[u64],
        except: Option<u64>,
        chosen: bool,
    ) -> Result<Vec<(u64, TakeVersion)>, &'static str> {
        let mut rows: Vec<(u64, TakeVersion)> = Vec::with_capacity(tracks.len());
        for &id in tracks {
            let track = self.track(id).ok_or("Missing track")?;
            let mut clips: Vec<AudioClip> = track
                .audio_clips
                .iter()
                .filter(|c| Some(c.id) != except)
                .cloned()
                .collect();
            clips.sort_by_key(|c| c.start_tick);
            let (midi, phrases) = self.version_midi_of(track, except);
            let linked = tracks.len() > 1;
            let choice = clips.iter().any(VersionClip::has_choice)
                || !linked && midi.iter().any(VersionClip::has_choice);
            if chosen && !choice
                || clips.len() > MAX_VERSION_CLIPS
                || midi.len() > MAX_VERSION_CLIPS
            {
                return Err(if linked { UNALIGNED } else { NO_TAKES });
            }
            for clip in clips.iter_mut().filter(|c| !c.takes.is_empty()) {
                clip.takes = clip.stored_takes();
            }
            rows.push((
                id,
                TakeVersion {
                    clips,
                    midi,
                    phrases,
                    ..TakeVersion::default()
                },
            ));
        }
        if !lined_up(rows.iter().map(|(_, v)| v.clips.as_slice())) {
            return Err(UNALIGNED);
        }
        Ok(rows)
    }

    pub fn rename_take_version(
        &mut self,
        track: u64,
        id: u64,
        name: &str,
    ) -> Result<(), &'static str> {
        let name = checked_name(name)?;
        let tracks = self.linked_version_tracks(track, id);
        if tracks.iter().filter_map(|&t| self.track(t)).any(|t| {
            t.take_versions
                .saved
                .iter()
                .any(|v| v.id != id && v.name == name)
        }) {
            return Err("There is already a version with that name");
        }
        for t in tracks {
            if let Some(track) = self.track_mut(t)
                && let Some(v) = track.take_versions.saved.iter_mut().find(|v| v.id == id)
            {
                v.name.clone_from(&name);
            }
        }
        Ok(())
    }

    /// Forgets version `id`. Clips, takes and recordings stay.
    pub fn delete_take_version(&mut self, track: u64, id: u64) -> bool {
        let tracks = self.linked_version_tracks(track, id);
        for &t in &tracks {
            if let Some(track) = self.track_mut(t) {
                let versions = &mut *track.take_versions;
                versions.saved.retain(|v| v.id != id);
                versions.playing = versions.playing.filter(|&playing| playing != id);
            }
        }
        !tracks.is_empty()
    }

    fn linked_version_tracks(&self, track: u64, id: u64) -> Vec<u64> {
        let group = self.track(track).map_or(0, |t| t.edit_group);
        self.tracks
            .iter()
            .filter(|t| t.id == track || (group != 0 && t.edit_group == group))
            .filter(|t| t.take_versions.get(id).is_some())
            .map(|t| t.id)
            .collect()
    }

    /// Plays version `id` on `track` and its linked tracks, or changes
    /// nothing. `is_missing` says whether a recording cannot be found.
    pub fn switch_take_version(
        &mut self,
        track: u64,
        id: u64,
        is_missing: impl Fn(&str) -> bool,
    ) -> Result<SwitchedVersion, TakeVersionError> {
        let tracks = self.version_tracks(track)?;
        let mut named = self.clone();
        named.name_midi_recordings(&tracks);
        let (mut switched, mut outcome) = named.switched(track, &tracks, id, &is_missing)?;
        // Linked copies follow once the switch is done.
        let mut followed = switched.clone();
        followed.follow_linked_phrases(self);
        if named.loses_notes(&followed, &tracks) {
            let kept = named.keep_before_switch(track, &tracks, id)?;
            (switched, outcome) = named.switched(track, &tracks, id, &is_missing)?;
            outcome.kept = Some(kept);
        }
        *self = switched;
        Ok(outcome)
    }

    /// The song after a switch to version `id`.
    fn switched(
        &self,
        track: u64,
        tracks: &[u64],
        id: u64,
        is_missing: &impl Fn(&str) -> bool,
    ) -> Result<(Self, SwitchedVersion), TakeVersionError> {
        let mut trial = self.clone();
        let mut outcome = SwitchedVersion::default();
        let mut missing = Vec::new();
        let mut placed = Vec::new();
        for &t in tracks {
            let plan = match trial.plan_version(t, id, is_missing, true) {
                Ok(plan) => plan,
                Err(TakeVersionError::Missing(parts)) => {
                    missing.extend(parts);
                    continue;
                }
                Err(error) => return Err(error),
            };
            trial.next_id = plan.next_id;
            let (audio, midi) = (plan.audio, plan.midi);
            if let Some(row) = trial.track_mut(t) {
                row.audio_clips = audio.clips;
                row.take_versions.playing = Some(id);
                row.take_versions.muted_by_switch = audio.muted_by_switch;
                row.take_versions
                    .muted_by_switch
                    .extend(&midi.muted_by_switch);
            }
            for done in [audio.outcome, trial.put_back_midi(self, t, id, midi)] {
                outcome.muted += done.muted;
                if t == track {
                    outcome.brought_back.extend(done.brought_back);
                }
            }
            placed.push(audio.placed);
        }
        if !missing.is_empty() {
            return Err(TakeVersionError::Missing(joined_parts(missing)));
        }
        if !lined_up(placed.iter().map(Vec::as_slice)) {
            return Err(UNALIGNED.into());
        }
        outcome.brought_back.sort_unstable();
        outcome.brought_back.dedup();
        Ok((trial, outcome))
    }

    /// The version that plays now, and whether it was changed since it was
    /// saved. `None` before any version is saved or chosen.
    #[must_use]
    pub fn playing_take_version(&self, track: u64) -> Option<(u64, bool)> {
        let versions = &self.track(track)?.take_versions;
        let plays = |id: u64| {
            self.linked_version_tracks(track, id)
                .iter()
                .all(|&t| self.track_plays_version(t, id))
        };
        let last = versions.playing.filter(|&id| versions.get(id).is_some());
        if let Some(id) = last
            && plays(id)
        {
            return Some((id, false));
        }
        versions
            .saved
            .iter()
            .find(|v| Some(v.id) != last && plays(v.id))
            .map(|v| (v.id, false))
            .or_else(|| last.map(|id| (id, true)))
    }

    fn track_plays_version(&self, track: u64, id: u64) -> bool {
        self.track(track).is_some_and(|row| {
            self.plan_version(track, id, &|_: &str| false, false)
                .is_ok_and(|plan| {
                    audio::same_sound(&row.audio_clips, &plan.audio.clips, &self.tempo_map())
                        && midi::same_notes(row, &plan.midi.clips)
                })
        })
    }

    /// Lays out version `id` on `track` without changing the project. With
    /// `lanes` off, MIDI take lanes may come out without newer takes.
    fn plan_version(
        &self,
        track_id: u64,
        id: u64,
        is_missing: &impl Fn(&str) -> bool,
        lanes: bool,
    ) -> Result<Plan, TakeVersionError> {
        let track = self.track(track_id).ok_or("Missing track")?;
        let version = track.take_versions.get(id).ok_or(UNALIGNED)?;
        let mut next_id = self.next_id.max(1);
        let audio = self.lay_out(
            track,
            &version.clips,
            &HashMap::new(),
            |clip: &AudioClip| {
                is_missing(&clip.file_path).then(|| MissingReason::File(clip.file_path.clone()))
            },
            true,
            &mut next_id,
        );
        let midi = self.lay_out_midi(track, version, lanes, &mut next_id);
        match (audio, midi) {
            (Ok(audio), Ok(midi)) => Ok(Plan {
                audio,
                midi,
                next_id,
            }),
            (audio, midi) => Err(TakeVersionError::Missing(
                [audio.err(), midi.err()]
                    .into_iter()
                    .flatten()
                    .flatten()
                    .collect(),
            )),
        }
    }

    /// Puts the clips `saved` in a version back among those of their kind on
    /// `track`, or says which parts cannot come back. Clips in `stays` are
    /// left where and as they are; those with a mute setting belong to the
    /// version, the others are a layer of their own. With `lanes` off, newer
    /// takes may be left out.
    fn lay_out<C: VersionClip>(
        &self,
        track: &Track,
        saved: &[C],
        stays: &HashMap<u64, Option<bool>>,
        missing_from: impl Fn(&C) -> Option<MissingReason>,
        lanes: bool,
        next_id: &mut u64,
    ) -> Result<Layout<C>, Vec<MissingPart>> {
        let tempo = self.tempo_map();
        let was_muted = |id: u64| track.take_versions.muted_by_switch.contains(&id);
        let heard: HashSet<u64> = C::on(track)
            .iter()
            .filter(|c| !c.muted() && !was_muted(c.id()))
            .map(VersionClip::id)
            .collect();
        let mut now = C::on(track).to_vec();
        for clip in &mut now {
            let muted = match stays.get(&clip.id()) {
                Some(Some(muted)) => *muted,
                _ => clip.muted() && !was_muted(clip.id()),
            };
            clip.set_muted(muted);
        }
        let is_part = |c: &C| matches!(stays.get(&c.id()), Some(Some(_)));
        let may_move: Vec<&C> = now
            .iter()
            .filter(|c| !stays.contains_key(&c.id()))
            .collect();
        let mut outcome = SwitchedVersion::default();

        // Where each run of saved clips belongs now.
        let runs = runs(saved);
        let shifts = self.run_shifts(&runs, &may_move, &tempo);
        let mut placed: Vec<C> = Vec::with_capacity(saved.len());
        let mut missing = Vec::new();
        for (run, shift) in runs.iter().zip(&shifts) {
            if shift.gone {
                let (start, end) = (
                    run[0].start(),
                    run.iter().map(|c| c.end()).max().unwrap_or_default(),
                );
                let moved_to = self.tracks.iter().find(|t| {
                    t.id != track.id
                        && C::on(t).iter().any(|c| {
                            run.iter()
                                .any(|saved| saved.id() == c.id() && shares_recording(*saved, c))
                        })
                });
                if let Some(other) = moved_to {
                    // A lone recording that lives elsewhere now still plays
                    // there. Takes to choose from are what a version is.
                    if run.iter().any(|c| c.has_choice()) {
                        missing.push(MissingPart {
                            start,
                            end,
                            reason: MissingReason::OtherTrack(other.name.clone()),
                        });
                    }
                    continue;
                }
                outcome.brought_back.push((start, end));
            }
            for saved in run {
                let mut clip = (*saved).clone();
                let start = (clip.start() as i64).saturating_add(shift.ticks).max(0) as u64;
                if start != clip.start() {
                    clip.move_to(start, &tempo);
                }
                if !clip.muted()
                    && let Some(reason) = missing_from(&clip)
                {
                    missing.push(MissingPart {
                        start: clip.start(),
                        end: clip.end(),
                        reason,
                    });
                }
                placed.push(clip);
            }
        }
        if !missing.is_empty() {
            return Err(missing);
        }

        // The clips it replaces: pieces of the same recordings where they
        // belong, or nudged. A copy placed elsewhere in the song stays.
        let outside_copies = outside_copies(&placed, &now);
        let places: Vec<WithTakes<'_, C>> = placed.iter().map(with_takes).collect();
        let member = |clip: &C| {
            placed
                .iter()
                .any(|p| overlaps(p, clip) && shares_recording(p, clip))
                || {
                    let clip = with_takes(clip);
                    places
                        .iter()
                        .any(|p| C::moved_by(p, &clip, &tempo).is_some_and(|by| by.abs() < BEAT))
                }
        };
        let members: Vec<&C> = may_move
            .iter()
            .copied()
            .filter(|c| !outside_copies.contains(&c.id()) && member(c))
            .collect();
        let member_ids: HashSet<u64> = members.iter().map(|c| c.id()).collect();
        let is_member = |id: u64| member_ids.contains(&id);

        let mut allocate = || {
            let id = *next_id;
            *next_id = next_id.saturating_add(1);
            id
        };
        let mut used: HashSet<u64> = self
            .tracks
            .iter()
            .flat_map(|t| {
                t.media_clips()
                    .map(|c| c.id)
                    .chain(t.clips.iter().map(|c| c.id))
            })
            .filter(|&id| !is_member(id))
            .collect();
        let mut restored = Vec::with_capacity(placed.len());
        let mut pieces = Vec::with_capacity(placed.len());
        // Sound does not depend on lanes that hold every recording.
        let lanes_from = if lanes || !C::LANES_HOLD_ALL {
            &members[..]
        } else {
            &[]
        };
        for clip in &placed {
            let mut ids = Vec::new();
            for mut piece in C::with_newer_takes(clip, lanes_from, &tempo, &mut allocate) {
                if !used.insert(piece.id()) {
                    piece.set_id(allocate());
                    used.insert(piece.id());
                }
                ids.push(piece.id());
                restored.push(piece);
            }
            pieces.push(ids);
        }

        // Newer recordings would play on top of the version's clips.
        let mut others: Vec<C> = now.iter().filter(|c| !is_member(c.id())).cloned().collect();
        let stayed = || now.iter().filter(|c| is_part(c));
        let newer = NewerRecordings {
            version: restored
                .iter()
                .chain(stayed())
                .filter(|c| !c.muted())
                .collect(),
            present: members
                .iter()
                .copied()
                .chain(stayed())
                .filter(|c| heard.contains(&c.id()))
                .collect(),
            lanes: members.iter().flat_map(|c| c.recordings()).collect(),
            now: &now,
        };
        let muted_by_switch: Vec<u64> = others
            .iter()
            .filter(|c| {
                !c.muted()
                    && !stays.contains_key(&c.id())
                    && !outside_copies.contains(&c.id())
                    && newer.clashes(c, was_muted(c.id()))
            })
            .map(VersionClip::id)
            .collect();
        drop(newer);
        for other in &mut others {
            if muted_by_switch.contains(&other.id()) {
                other.set_muted(true);
            }
        }
        outcome.muted = muted_by_switch.len();
        // Whatever the version has no room for stays on the track, muted.
        if !C::LANES_HOLD_ALL {
            let mut left_over: Vec<C> = Vec::new();
            for clip in &members {
                let is_kept = |recording| {
                    restored
                        .iter()
                        .chain(&others)
                        .chain(&left_over)
                        .any(|c| c.recordings().any(|r| r == recording))
                };
                if clip.recordings().any(|recording| !is_kept(recording)) {
                    let mut clip = (*clip).clone();
                    outcome.muted += usize::from(!clip.muted());
                    clip.set_muted(true);
                    if !used.insert(clip.id()) {
                        clip.set_id(allocate());
                        used.insert(clip.id());
                    }
                    left_over.push(clip);
                }
            }
            others.extend(left_over);
        }
        let at = now
            .iter()
            .position(|c| is_member(c.id()))
            .map_or(others.len(), |first| {
                now[..first].iter().filter(|c| !is_member(c.id())).count()
            });
        others.splice(at..at, restored);
        Ok(Layout {
            clips: others,
            placed,
            pieces,
            outcome,
            muted_by_switch,
        })
    }

    /// How far each run of saved clips moved in the song.
    fn run_shifts<C: VersionClip>(
        &self,
        runs: &[Vec<&C>],
        now: &[&C],
        tempo: &TempoMap,
    ) -> Vec<RunShift> {
        let now: Vec<WithTakes<'_, C>> = now.iter().copied().map(with_takes).collect();
        let found: Vec<Option<i64>> = runs
            .iter()
            .map(|run| {
                let run: Vec<WithTakes<'_, C>> = run.iter().copied().map(with_takes).collect();
                let mut covered: BTreeMap<i64, u64> = BTreeMap::new();
                for entry in &now {
                    let clip = entry.0;
                    // What this clip would cover, for each distance it fits.
                    let mut fits: BTreeMap<i64, u64> = BTreeMap::new();
                    // Most clips are where they were, so look there first.
                    let (here, elsewhere): (Vec<_>, Vec<_>) =
                        run.iter().partition(|(saved, _)| overlaps(*saved, clip));
                    let last_here = here.len();
                    for (index, pair) in here.into_iter().chain(elsewhere).enumerate() {
                        if index >= last_here && fits.contains_key(&0) {
                            break;
                        }
                        let saved = pair.0;
                        let Some(by) = C::moved_by(pair, entry, tempo) else {
                            continue;
                        };
                        // Any repetition of a loop can be the one that moved.
                        let (cycle, repeats) = saved
                            .cycle()
                            .map_or((0, 0), |cycle| (cycle as i64, saved.length() / cycle));
                        for repeat in 0..=repeats.min(1_024) as i64 {
                            let by = by - repeat * cycle;
                            let start = (saved.start() as i64).saturating_add(by).max(0) as u64;
                            let ticks = start
                                .saturating_add(saved.length())
                                .min(clip.end())
                                .saturating_sub(start.max(clip.start()));
                            if ticks > 0 {
                                // A whole clip can hold several saved pieces.
                                let fit = fits.entry(by).or_default();
                                *fit = (*fit + ticks).min(clip.length());
                            }
                        }
                    }
                    for (by, ticks) in fits {
                        *covered.entry(by).or_default() += ticks;
                    }
                }
                let total: u64 = run.iter().map(|(c, _)| c.length()).sum();
                let near: u64 = covered
                    .iter()
                    .filter(|(by, _)| by.abs() < BEAT)
                    .map(|(_, ticks)| ticks)
                    .sum();
                let far = covered
                    .iter()
                    .filter(|(by, _)| by.abs() >= BEAT)
                    .max_by_key(|(by, ticks)| (**ticks, std::cmp::Reverse(by.abs())))
                    .map(|(by, ticks)| (*by, *ticks));
                match far {
                    Some((by, ticks)) if ticks > near && near.saturating_mul(2) < total => Some(by),
                    None if near == 0 => None,
                    _ => Some(0),
                }
            })
            .collect();
        let mut distinct: Vec<i64> = found.iter().flatten().copied().collect();
        distinct.sort_unstable();
        distinct.dedup();
        let together = matches!(distinct[..], [_]).then(|| distinct[0]);
        let meter = self.signature_map();
        runs.iter()
            .zip(found)
            .map(|(run, found)| {
                let start = run[0].start();
                let ticks = match (together, found) {
                    (Some(by), _) => by,
                    (None, Some(by)) => {
                        let to = (start as i64).saturating_add(by).max(0) as u64;
                        let phase = |tick| tick - meter.floor(tick, GridDivision::Bar);
                        if phase(start) == phase(to) { by } else { 0 }
                    }
                    (None, None) => 0,
                };
                RunShift {
                    ticks,
                    gone: found.is_none(),
                }
            })
            .collect()
    }

    /// Versions belong to their takes: when every clip they cover was moved
    /// to one other track in this edit, they go along.
    pub(crate) fn carry_take_versions(&mut self, before: &Self) {
        for old in &before.tracks {
            if old.take_versions.saved.is_empty() {
                continue;
            }
            let Some(now) = self.track(old.id) else {
                continue;
            };
            if (now.audio_clips == old.audio_clips && now.clips == old.clips)
                || now.take_versions != old.take_versions
                || now.has_take_choice()
            {
                continue;
            }
            fn choices<C: VersionClip>(clips: &[C]) -> Vec<u64> {
                let with_takes = clips.iter().filter(|c| c.has_choice());
                with_takes.map(VersionClip::id).collect()
            }
            let (audio, midi) = (choices(&old.audio_clips), choices(&old.clips));
            let target = self.tracks.iter().find(|t| {
                t.id != old.id
                    && !(audio.is_empty() && midi.is_empty())
                    && audio
                        .iter()
                        .all(|id| t.audio_clips.iter().any(|c| c.id == *id))
                    && midi.iter().all(|id| t.clips.iter().any(|c| c.id == *id))
            });
            let Some(target) = target.map(|t| t.id) else {
                continue;
            };
            let moved = self
                .track_mut(old.id)
                .map(|t| std::mem::take(&mut t.take_versions))
                .unwrap_or_default();
            let Some(track) = self.track_mut(target) else {
                continue;
            };
            let versions = &mut *track.take_versions;
            versions.playing = moved.playing;
            for version in &moved.saved {
                let mut version = version.clone();
                if versions.has_name(&version.name) {
                    version.name = (2..)
                        .map(|n| format!("{} {n}", version.name))
                        .find(|name| !versions.has_name(name))
                        .unwrap_or_default();
                }
                versions.saved.push(version);
            }
            versions.tidy();
        }
    }

    /// Before a new recording takes the place of a comp made of several
    /// clips, keeps that comp as a version unless one already plays it.
    /// Returns `false` when it could not be kept.
    pub(super) fn keep_comp_before_take(&mut self, track: u64, new_clip: u64, take: usize) -> bool {
        let mut without = self.clone();
        if let Some(t) = without.track_mut(track) {
            t.audio_clips.retain(|c| c.id != new_clip);
            t.clips.retain(|c| c.id != new_clip);
        }
        // Only this track counts: a linked one may have its new take already.
        if without.track(track).is_some_and(|t| {
            t.take_versions
                .saved
                .iter()
                .any(|v| without.track_plays_version(track, v.id))
        }) {
            return true;
        }
        let taken = |name: &str| {
            self.track(track)
                .is_some_and(|t| t.take_versions.has_name(name))
        };
        let name = format!("Before take {take}");
        let name = std::iter::once(name.clone())
            .chain((2..).map(|n| format!("{name} ({n})")))
            .find(|name| !taken(name))
            .unwrap_or_default();
        self.save_take_version_except(track, &name, Some(new_clip), true)
            .is_ok()
    }
}

/// What tells a newer recording, which the version is to play without, from
/// a layer that was recorded along with it.
struct NewerRecordings<'a, C: VersionClip> {
    /// The version's clips and the clips they replace, where audible.
    version: Vec<&'a C>,
    present: Vec<&'a C>,
    /// Every recording in the take lanes of the replaced clips.
    lanes: HashSet<C::Recording<'a>>,
    now: &'a [C],
}

impl<'a, C: VersionClip> NewerRecordings<'a, C> {
    fn clashes(&self, clip: &'a C, muted_before: bool) -> bool {
        let under =
            |clips: &[&C], over: &C| -> u64 { clips.iter().map(|c| overlap_ticks(*c, over)).sum() };
        let Some(playing) = clip.recordings().next() else {
            return false;
        };
        // Part of a later take of the same phrase, like its lead-in.
        if muted_before || self.lanes.contains(&playing) {
            let near = |c: &&C| {
                clip.start() < c.end().saturating_add(BEAT as u64)
                    && c.start() < clip.end().saturating_add(BEAT as u64)
            };
            return self.version.iter().any(near);
        }
        if under(&self.version, clip) == 0 {
            return false;
        }
        // It took the place of the version's clips, or plays beside them.
        // All clips of one recording count together, however it was cut.
        let (mut then, mut still) = (0, 0);
        for part in self
            .now
            .iter()
            .filter(|c| c.recordings().next() == Some(playing))
        {
            then += under(&self.version, part);
            still += under(&self.present, part);
        }
        still.saturating_mul(2) < then
    }
}

struct RunShift {
    ticks: i64,
    /// None of its recordings are on the track any more.
    gone: bool,
}

/// Neighbouring parts missing for the same reason, as one.
fn joined_parts(mut parts: Vec<MissingPart>) -> Vec<MissingPart> {
    parts.sort_by_key(|p| p.start);
    let mut out: Vec<MissingPart> = Vec::new();
    for part in parts {
        match out
            .iter_mut()
            .find(|p| p.reason == part.reason && part.start <= p.end)
        {
            Some(joined) => joined.end = joined.end.max(part.end),
            None => out.push(part),
        }
    }
    out
}

fn checked_name(name: &str) -> Result<String, &'static str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_VERSION_NAME_CHARS {
        return Err("Give the version a short name");
    }
    Ok(name.to_owned())
}

/// Whether every linked track has clips at the same places.
fn lined_up<'a>(rows: impl Iterator<Item = &'a [AudioClip]>) -> bool {
    let mut spans = rows.map(|clips| {
        let mut spans: Vec<_> = clips
            .iter()
            .map(|c| (c.start_tick, c.length_ticks))
            .collect();
        spans.sort_unstable();
        spans
    });
    let first = spans.next();
    spans.all(|row| Some(&row) == first.as_ref())
}

/// Saved clips grouped into phrases: less than a beat apart.
fn runs<C: VersionClip>(clips: &[C]) -> Vec<Vec<&C>> {
    let mut sorted: Vec<&C> = clips.iter().collect();
    sorted.sort_by_key(|c| c.start());
    let mut runs: Vec<Vec<&C>> = Vec::new();
    let mut end = 0_u64;
    for clip in sorted {
        match runs.last_mut() {
            Some(run) if clip.start() < end.saturating_add(BEAT as u64) => run.push(clip),
            _ => runs.push(vec![clip]),
        }
        end = end.max(clip.end());
    }
    runs
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod midi_tests;
