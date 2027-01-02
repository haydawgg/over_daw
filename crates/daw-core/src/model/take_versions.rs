//! Saved versions of a track's take choices ("A", "B"...), to switch between
//! while more takes are recorded.
//!
//! A version is a copy of the track's audio clips as they sounded when it was
//! saved: which take plays where, with its edges, fades, level, pitch and
//! warp. Clips are matched by the recording they play and where it sits in
//! the song, never by take number, name or clip ID, so later recording,
//! splitting and re-choosing cannot make a version point at the wrong take.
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
//! stay, and switching is all or nothing.

use super::*;
use std::collections::BTreeMap;

/// Most versions one track keeps.
pub const MAX_TAKE_VERSIONS: usize = 32;
const MAX_VERSION_CLIPS: usize = 4_096;
const MAX_VERSION_NAME_CHARS: usize = 60;
const BEAT: i64 = PPQ as i64;
/// Two passes of one file this close together are one take, slipped.
const SAME_TAKE_SECS: f64 = 0.25;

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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TakeVersion {
    pub id: u64,
    pub name: String,
    pub clips: Vec<AudioClip>,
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
        self.saved
            .retain(|v| !v.clips.is_empty() && v.clips.len() <= MAX_VERSION_CLIPS);
        for version in &mut self.saved {
            version.name = version.name.chars().take(MAX_VERSION_NAME_CHARS).collect();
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
}

const NO_TAKES: &str = "Versions need an audio clip with two or more takes on this track";
const FROZEN: &str = "Unfreeze the track to save or switch versions";
const UNALIGNED: &str = "The linked tracks no longer line up. Match their takes or set Edit group to Off, then try again";

fn overlaps(a: &AudioClip, b: &AudioClip) -> bool {
    a.start_tick < b.end_tick() && b.start_tick < a.end_tick()
}

fn overlap_ticks(a: &AudioClip, b: &AudioClip) -> u64 {
    a.end_tick()
        .min(b.end_tick())
        .saturating_sub(a.start_tick.max(b.start_tick))
}

fn files_of(clip: &AudioClip) -> impl Iterator<Item = &str> {
    std::iter::once(clip.file_path.as_str()).chain(clip.takes.iter().map(|t| t.file_path.as_str()))
}

fn shares_recording(a: &AudioClip, b: &AudioClip) -> bool {
    files_of(a).any(|file| files_of(b).any(|other| other == file))
}

/// Source starts identify separate placements of the same recorded material.
/// Use exact offsets: copying a clip copies these values, whereas splitting a
/// recording advances its offset.
fn starts_of(clip: &AudioClip) -> impl Iterator<Item = (&str, u64)> {
    std::iter::once((clip.file_path.as_str(), clip.offset_secs.to_bits())).chain(
        clip.takes
            .iter()
            .map(|t| (t.file_path.as_str(), t.offset_secs.to_bits())),
    )
}

/// When the original is still in place, another copy outside the entire
/// version is neither a nudged original nor the lead-in of a new take.
fn outside_copies(placed: &[AudioClip], now: &[AudioClip]) -> HashSet<u64> {
    let saved_by_id: BTreeMap<_, _> = placed.iter().map(|p| (p.id, p)).collect();
    let mut anchored = HashSet::new();
    for clip in now {
        if let Some(saved) = saved_by_id.get(&clip.id)
            && clip.start_tick == saved.start_tick
        {
            anchored.extend(starts_of(saved).filter(|s| starts_of(clip).any(|here| here == *s)));
        }
    }
    now.iter()
        .filter(|c| {
            !saved_by_id.contains_key(&c.id)
                && starts_of(c).any(|s| anchored.contains(&s))
                && !placed.iter().any(|p| overlaps(p, c))
        })
        .map(|c| c.id)
        .collect()
}

/// Finds one take in another list. Loop recording puts every pass in one
/// file, so there the place in the file tells them apart. A pass alone in its
/// file is the same take however far it was slipped.
struct TakeFinder(HashSet<String>);

impl TakeFinder {
    fn new<'a>(clips: impl IntoIterator<Item = &'a AudioClip>) -> Self {
        let mut shared = HashSet::new();
        for clip in clips {
            for (index, take) in clip.takes.iter().enumerate() {
                if clip.takes[..index]
                    .iter()
                    .any(|t| t.file_path == take.file_path)
                {
                    shared.insert(take.file_path.clone());
                }
            }
        }
        Self(shared)
    }

    /// Where in `takes` the take `take` is, both cut to the same start.
    fn find(&self, takes: &[AudioTake], take: &AudioTake) -> Option<usize> {
        let gap = |t: &AudioTake| (t.offset_secs - take.offset_secs).abs();
        let (index, nearest) = takes
            .iter()
            .enumerate()
            .filter(|(_, t)| t.file_path == take.file_path)
            .min_by(|a, b| gap(a.1).total_cmp(&gap(b.1)))?;
        (gap(nearest) < SAME_TAKE_SECS || !self.0.contains(&take.file_path)).then_some(index)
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
    let stretched = clip.follow_tempo || !clip.warp_markers.is_empty();
    if stretched && !(clip.start_tick..clip.end_tick()).contains(&at) {
        return Vec::new();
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
    takes.retain_mut(|take| {
        take.offset_secs += if take.file_path == clip.file_path {
            mapped
        } else {
            plain
        };
        let keep = take.offset_secs > -5.0e-4;
        take.offset_secs = take.offset_secs.max(0.0);
        keep
    });
    takes
}

fn placed_at(clip: &AudioClip, by: i64) -> AudioClip {
    let mut clip = clip.clone();
    clip.start_tick = (clip.start_tick as i64).saturating_add(by).max(0) as u64;
    clip
}

/// A clip and the takes it offers.
type WithTakes<'a> = (&'a AudioClip, Vec<AudioTake>);

fn with_takes(clip: &AudioClip) -> WithTakes<'_> {
    (clip, clip.stored_takes())
}

/// How far `now` sits from where its recording was in `saved`, in ticks.
fn moved_by(
    (saved, old_takes): &WithTakes<'_>,
    (now, new_takes): &WithTakes<'_>,
    tempo: &TempoMap,
) -> Option<i64> {
    let start = tempo.tick_to_seconds(saved.start_tick);
    let plain = !saved.follow_tempo && saved.warp_markers.is_empty();
    let expected = |slip: f64| -> i64 {
        if !plain && (0.0..saved.source_duration_secs(tempo) - 1.0e-6).contains(&slip) {
            let offset = saved.tick_offset_at_source_secs(saved.offset_secs + slip, tempo);
            return saved.start_tick.saturating_add(offset) as i64;
        }
        let at = start + slip;
        if at < 0.0 {
            -(tempo.seconds_to_tick(-at) as i64)
        } else {
            tempo.seconds_to_tick(at) as i64
        }
    };
    let mut candidates = Vec::new();
    for old in old_takes {
        for new in new_takes {
            if old.file_path == new.file_path {
                candidates
                    .push(now.start_tick as i64 - expected(new.offset_secs - old.offset_secs));
            }
        }
    }
    // Passes of one loop recording match each other a cycle apart too. The
    // true distance is the one most of them agree on.
    let votes = |shift: i64| {
        candidates
            .iter()
            .filter(|c| (**c - shift).abs() < BEAT / 4)
            .count()
    };
    let mut shift = candidates
        .iter()
        .copied()
        .max_by_key(|&c| (votes(c), std::cmp::Reverse(c.abs())))?;
    if saved.looped && overlaps(saved, now) {
        // Any later repetition of a loop is the same place.
        let cycle = saved.loop_cycle_ticks().max(1) as i64;
        let phase = shift.rem_euclid(cycle);
        if phase <= 1 || cycle - phase <= 1 {
            shift = 0;
        }
    }
    Some(if shift.abs() <= 2 { 0 } else { shift })
}

/// One stretch of sound, with splits that change nothing joined up.
#[derive(Debug, Clone)]
struct Heard {
    clip: AudioClip,
    /// Source position at the end.
    source_end: f64,
    /// Whole fades in song ticks: anchor and length, `(0, 0)` for none.
    fade_in: (i64, u64),
    fade_out: (i64, u64),
}

impl Heard {
    fn new(clip: &AudioClip, tempo: &TempoMap) -> Self {
        let (start, end) = (clip.start_tick as i64, clip.end_tick() as i64);
        let fade = |ticks: u64, hidden: u64, anchor: i64| {
            if ticks > hidden {
                (anchor, ticks)
            } else {
                (0, 0)
            }
        };
        let mut plain = clip.clone();
        // Not heard: identity, labels and the takes that are not playing.
        plain.id = 0;
        plain.name.clear();
        plain.takes.clear();
        plain.active_take = 0;
        plain.color = None;
        plain.recording_gaps.clear();
        plain.recording_errors = 0;
        plain.unwarped_take_window = None;
        Self {
            source_end: clip.offset_secs + tempo.tick_to_seconds(clip.end_tick())
                - tempo.tick_to_seconds(clip.start_tick),
            fade_in: fade(
                clip.fade_in_ticks,
                clip.fade_in_offset_ticks,
                start - clip.fade_in_offset_ticks as i64,
            ),
            fade_out: fade(
                clip.fade_out_ticks,
                clip.fade_out_offset_ticks,
                end + clip.fade_out_offset_ticks as i64,
            ),
            clip: plain,
        }
    }

    fn is_plain(&self) -> bool {
        !self.clip.looped && !self.clip.follow_tempo && self.clip.warp_markers.is_empty()
    }

    fn same_settings(&self, other: &Self) -> bool {
        let (a, b) = (&self.clip, &other.clip);
        a.file_path == b.file_path
            && (a.gain - b.gain).abs() < 1.0e-6
            && a.pitch_semitones == b.pitch_semitones
            && a.detune_cents.to_bits() == b.detune_cents.to_bits()
            && a.stretch_mode == b.stretch_mode
    }

    /// Adds `next` when nothing audible separates the two.
    fn join(&mut self, next: &Self) -> bool {
        let none = |fade: (i64, u64)| fade.1 == 0;
        let joins = self.is_plain()
            && next.is_plain()
            && self.same_settings(next)
            && self.clip.end_tick() == next.clip.start_tick
            && (self.source_end - next.clip.offset_secs).abs() < 1.0e-5
            && (none(self.fade_out) || self.fade_out == next.fade_out)
            && (none(next.fade_in) || self.fade_in == next.fade_in);
        if joins {
            self.clip.length_ticks += next.clip.length_ticks;
            self.source_end = next.source_end;
            self.fade_out = next.fade_out;
        }
        joins
    }

    fn sounds_like(&self, other: &Self) -> bool {
        let (a, b) = (&self.clip, &other.clip);
        self.same_settings(other)
            && (a.start_tick, a.length_ticks) == (b.start_tick, b.length_ticks)
            && (a.offset_secs - b.offset_secs).abs() < 1.0e-5
            && self.fade_in == other.fade_in
            && self.fade_out == other.fade_out
            && (self.fade_in.1 == 0 || a.fade_in_curve == b.fade_in_curve)
            && (self.fade_out.1 == 0 || a.fade_out_curve == b.fade_out_curve)
            && (self.is_plain() && other.is_plain()
                || (a.looped, a.follow_tempo, a.loop_length_ticks)
                    == (b.looped, b.follow_tempo, b.loop_length_ticks)
                    && a.source_window_secs == b.source_window_secs
                    && a.warp_markers == b.warp_markers)
    }
}

fn heard(clips: &[AudioClip], tempo: &TempoMap) -> Vec<Heard> {
    let mut all: Vec<Heard> = clips
        .iter()
        .filter(|c| !c.muted)
        .map(|c| Heard::new(c, tempo))
        .collect();
    let in_order = |a: &Heard, b: &Heard| {
        (a.clip.start_tick, a.clip.length_ticks, &a.clip.file_path)
            .cmp(&(b.clip.start_tick, b.clip.length_ticks, &b.clip.file_path))
            .then(a.clip.offset_secs.total_cmp(&b.clip.offset_secs))
    };
    all.sort_by(in_order);
    let mut out: Vec<Heard> = Vec::with_capacity(all.len());
    for next in all {
        if !out.iter_mut().rev().take(8).any(|h| h.join(&next)) {
            out.push(next);
        }
    }
    out.sort_by(in_order);
    out
}

fn same_sound(a: &[AudioClip], b: &[AudioClip], tempo: &TempoMap) -> bool {
    let (a, b) = (heard(a, tempo), heard(b, tempo));
    a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| a.sounds_like(b))
}

/// A track's clips after switching to a version.
struct Plan {
    clips: Vec<AudioClip>,
    /// The version's own clips, where they belong now.
    placed: Vec<AudioClip>,
    outcome: SwitchedVersion,
    muted_by_switch: Vec<u64>,
    next_id: u64,
}

impl Project {
    fn version_tracks(&self, track: u64) -> Result<Vec<u64>, &'static str> {
        let source = self.track(track).ok_or("Missing track")?;
        let group: Vec<&Shared<Track>> = self
            .tracks
            .iter()
            .filter(|t| {
                t.id == track || (source.edit_group != 0 && t.edit_group == source.edit_group)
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
        self.version_tracks(track).is_ok()
            && self
                .track(track)
                .is_some_and(|t| t.audio_clips.iter().any(|c| c.takes.len() > 1))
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
        self.save_take_version_except(track, name, None)
    }

    fn save_take_version_except(
        &mut self,
        track: u64,
        name: &str,
        except: Option<u64>,
    ) -> Result<u64, &'static str> {
        // Kept for a recording: the new take plays next, not this version.
        let plays = except.is_none();
        let name = checked_name(name)?;
        let tracks = self.version_tracks(track)?;
        for t in tracks.iter().filter_map(|&t| self.track(t)) {
            if t.take_versions.saved.len() >= MAX_TAKE_VERSIONS {
                return Err("A track keeps up to 32 versions. Delete one first");
            }
            if t.take_versions.has_name(&name) {
                return Err("There is already a version with that name");
            }
        }
        let rows = self.version_clips(&tracks, except)?;
        let id = self.allocate_id();
        for (track, clips) in rows {
            if let Some(t) = self.track_mut(track) {
                t.take_versions.saved.push(TakeVersion {
                    id,
                    name: name.clone(),
                    clips,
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
        for (track, clips) in self.version_clips(&tracks, None)? {
            if let Some(t) = self.track_mut(track) {
                let versions = &mut *t.take_versions;
                if let Some(version) = versions.saved.iter_mut().find(|v| v.id == id) {
                    version.clips = clips;
                }
                versions.playing = Some(id);
            }
        }
        Ok(())
    }

    fn version_clips(
        &self,
        tracks: &[u64],
        except: Option<u64>,
    ) -> Result<Vec<(u64, Vec<AudioClip>)>, &'static str> {
        let mut rows: Vec<(u64, Vec<AudioClip>)> = Vec::with_capacity(tracks.len());
        for &id in tracks {
            let track = self.track(id).ok_or("Missing track")?;
            let mut clips: Vec<AudioClip> = track
                .audio_clips
                .iter()
                .filter(|c| Some(c.id) != except)
                .cloned()
                .collect();
            clips.sort_by_key(|c| c.start_tick);
            if !clips.iter().any(|c| c.takes.len() > 1) || clips.len() > MAX_VERSION_CLIPS {
                return Err(if tracks.len() > 1 {
                    UNALIGNED
                } else {
                    NO_TAKES
                });
            }
            for clip in clips.iter_mut().filter(|c| !c.takes.is_empty()) {
                clip.takes = clip.stored_takes();
            }
            rows.push((id, clips));
        }
        if !lined_up(rows.iter().map(|(_, clips)| clips.as_slice())) {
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
        let mut trial = self.clone();
        let mut outcome = SwitchedVersion::default();
        let mut missing = Vec::new();
        let mut placed = Vec::new();
        for t in self.version_tracks(track)? {
            let plan = match trial.plan_version(t, id, &is_missing) {
                Ok(plan) => plan,
                Err(TakeVersionError::Missing(parts)) => {
                    missing.extend(parts);
                    continue;
                }
                Err(error) => return Err(error),
            };
            trial.next_id = plan.next_id;
            if let Some(row) = trial.track_mut(t) {
                row.audio_clips = plan.clips;
                row.take_versions.playing = Some(id);
                row.take_versions.muted_by_switch = plan.muted_by_switch;
            }
            outcome.muted += plan.outcome.muted;
            if t == track {
                outcome.brought_back = plan.outcome.brought_back;
            }
            placed.push(plan.placed);
        }
        if !missing.is_empty() {
            return Err(TakeVersionError::Missing(joined_parts(missing)));
        }
        if !lined_up(placed.iter().map(Vec::as_slice)) {
            return Err(UNALIGNED.into());
        }
        *self = trial;
        Ok(outcome)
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
            self.plan_version(track, id, &|_: &str| false)
                .is_ok_and(|plan| same_sound(&row.audio_clips, &plan.clips, &self.tempo_map()))
        })
    }

    /// Lays out version `id` on `track` without changing the project.
    fn plan_version(
        &self,
        track_id: u64,
        id: u64,
        is_missing: &impl Fn(&str) -> bool,
    ) -> Result<Plan, TakeVersionError> {
        let track = self.track(track_id).ok_or("Missing track")?;
        let version = track.take_versions.get(id).ok_or(UNALIGNED)?;
        let tempo = self.tempo_map();
        let mut now = track.audio_clips.clone();
        let was_muted = |id: u64| track.take_versions.muted_by_switch.contains(&id);
        for clip in &mut now {
            clip.muted &= !was_muted(clip.id);
        }
        let mut outcome = SwitchedVersion::default();

        // Where each run of saved clips belongs now.
        let runs = runs(&version.clips);
        let shifts = self.run_shifts(&runs, &now, &tempo);
        let mut placed: Vec<AudioClip> = Vec::with_capacity(version.clips.len());
        let mut missing = Vec::new();
        for (run, shift) in runs.iter().zip(&shifts) {
            if shift.gone {
                let (start, end) = (
                    run[0].start_tick,
                    run.iter().map(|c| c.end_tick()).max().unwrap_or_default(),
                );
                let moved_to = self.tracks.iter().find(|t| {
                    t.id != track_id
                        && t.audio_clips.iter().any(|c| {
                            run.iter()
                                .any(|saved| saved.id == c.id && shares_recording(saved, c))
                        })
                });
                if let Some(other) = moved_to {
                    // A lone recording that lives elsewhere now still plays
                    // there. Takes to choose from are what a version is.
                    if run.iter().any(|c| c.takes.len() > 1) {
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
                let start = (clip.start_tick as i64).saturating_add(shift.ticks).max(0) as u64;
                if start != clip.start_tick {
                    clip.retime(&tempo, &tempo, start);
                }
                if !clip.muted && is_missing(&clip.file_path) {
                    missing.push(MissingPart {
                        start: clip.start_tick,
                        end: clip.end_tick(),
                        reason: MissingReason::File(clip.file_path.clone()),
                    });
                }
                placed.push(clip);
            }
        }
        if !missing.is_empty() {
            return Err(TakeVersionError::Missing(missing));
        }

        // The clips it replaces: pieces of the same recordings where they
        // belong, or nudged. A copy placed elsewhere in the song stays.
        let outside_copies = outside_copies(&placed, &now);
        let places: Vec<WithTakes<'_>> = placed.iter().map(with_takes).collect();
        let member = |clip: &AudioClip| {
            placed
                .iter()
                .any(|p| overlaps(p, clip) && shares_recording(p, clip))
                || {
                    let clip = with_takes(clip);
                    places
                        .iter()
                        .any(|p| moved_by(p, &clip, &tempo).is_some_and(|by| by.abs() < BEAT))
                }
        };
        let members: Vec<&AudioClip> = now
            .iter()
            .filter(|c| !outside_copies.contains(&c.id) && member(c))
            .collect();
        let is_member = |id: u64| members.iter().any(|c| c.id == id);

        let mut next_id = self.next_id.max(1);
        let mut allocate = || {
            let id = next_id;
            next_id = next_id.saturating_add(1);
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
        for clip in &placed {
            for mut piece in with_newer_takes(clip, &members, &tempo, &mut allocate) {
                if !used.insert(piece.id) {
                    piece.id = allocate();
                    used.insert(piece.id);
                }
                restored.push(piece);
            }
        }

        // Newer recordings would play on top of the version's clips.
        let mut others: Vec<AudioClip> = now.iter().filter(|c| !is_member(c.id)).cloned().collect();
        let newer = NewerRecordings {
            version: restored.iter().filter(|c| !c.muted).collect(),
            present: members
                .iter()
                .copied()
                .filter(|c| !c.muted && !was_muted(c.id))
                .collect(),
            lanes: members.iter().flat_map(|c| files_of(c)).collect(),
            now: &now,
        };
        let muted_by_switch: Vec<u64> = others
            .iter()
            .filter(|c| {
                !c.muted && !outside_copies.contains(&c.id) && newer.clashes(c, was_muted(c.id))
            })
            .map(|c| c.id)
            .collect();
        drop(newer);
        for other in &mut others {
            other.muted |= muted_by_switch.contains(&other.id);
        }
        outcome.muted = muted_by_switch.len();
        // Whatever the version has no room for stays on the track, muted.
        let mut kept: HashSet<String> = restored
            .iter()
            .chain(&others)
            .flat_map(|c| files_of(c).map(str::to_owned))
            .collect();
        for clip in &members {
            if files_of(clip).any(|file| !kept.contains(file)) {
                let mut clip = (*clip).clone();
                outcome.muted += usize::from(!clip.muted);
                clip.muted = true;
                if !used.insert(clip.id) {
                    clip.id = allocate();
                    used.insert(clip.id);
                }
                kept.extend(files_of(&clip).map(str::to_owned));
                others.push(clip);
            }
        }
        let at = now
            .iter()
            .position(|c| is_member(c.id))
            .map_or(others.len(), |first| {
                now[..first].iter().filter(|c| !is_member(c.id)).count()
            });
        others.splice(at..at, restored);
        Ok(Plan {
            clips: others,
            placed,
            outcome,
            muted_by_switch,
            next_id,
        })
    }

    /// How far each run of saved clips moved in the song.
    fn run_shifts(
        &self,
        runs: &[Vec<&AudioClip>],
        now: &[AudioClip],
        tempo: &TempoMap,
    ) -> Vec<RunShift> {
        let now: Vec<WithTakes<'_>> = now.iter().map(with_takes).collect();
        let found: Vec<Option<i64>> = runs
            .iter()
            .map(|run| {
                let run: Vec<WithTakes<'_>> = run.iter().copied().map(with_takes).collect();
                let mut covered: BTreeMap<i64, u64> = BTreeMap::new();
                for entry in &now {
                    let clip = entry.0;
                    // What this clip would cover, for each distance it fits.
                    let mut fits: BTreeMap<i64, u64> = BTreeMap::new();
                    // Most clips are where they were, so look there first.
                    let (here, elsewhere): (Vec<_>, Vec<_>) =
                        run.iter().partition(|(saved, _)| overlaps(saved, clip));
                    for pair in here.into_iter().chain(elsewhere) {
                        let saved = pair.0;
                        let Some(by) = moved_by(pair, entry, tempo) else {
                            continue;
                        };
                        // Any repetition of a loop can be the one that moved.
                        let (cycle, repeats) = if saved.looped {
                            let cycle = saved.loop_cycle_ticks().max(1);
                            (cycle as i64, saved.length_ticks / cycle)
                        } else {
                            (0, 0)
                        };
                        for repeat in 0..=repeats.min(1_024) as i64 {
                            let by = by - repeat * cycle;
                            let ticks = overlap_ticks(&placed_at(saved, by), clip);
                            if ticks > 0 {
                                let most = fits.entry(by).or_default();
                                *most = ticks.max(*most);
                            }
                        }
                        if by == 0 && !saved.looped && fits.contains_key(&0) {
                            break;
                        }
                    }
                    for (by, ticks) in fits {
                        *covered.entry(by).or_default() += ticks;
                    }
                }
                let total: u64 = run.iter().map(|(c, _)| c.length_ticks).sum();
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
                    Some((by, ticks))
                        if ticks > near && (near.saturating_mul(2) < total || ticks >= total) =>
                    {
                        Some(by)
                    }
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
                let start = run[0].start_tick;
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
            if now.audio_clips == old.audio_clips
                || now.take_versions != old.take_versions
                || now.audio_clips.iter().any(|c| c.takes.len() > 1)
            {
                continue;
            }
            let ids: Vec<u64> = old
                .audio_clips
                .iter()
                .filter(|c| c.takes.len() > 1)
                .map(|c| c.id)
                .collect();
            let target = self.tracks.iter().find(|t| {
                t.id != old.id
                    && !ids.is_empty()
                    && ids
                        .iter()
                        .all(|id| t.audio_clips.iter().any(|c| c.id == *id))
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
        self.save_take_version_except(track, &name, Some(new_clip))
            .is_ok()
    }
}

/// What tells a newer recording, which the version is to play without, from
/// a layer that was sung along with it.
struct NewerRecordings<'a> {
    /// The version's clips and the clips they replace, where audible.
    version: Vec<&'a AudioClip>,
    present: Vec<&'a AudioClip>,
    /// Every recording in the take lanes of the replaced clips.
    lanes: HashSet<&'a str>,
    now: &'a [AudioClip],
}

impl NewerRecordings<'_> {
    fn clashes(&self, clip: &AudioClip, muted_before: bool) -> bool {
        let under = |clips: &mut dyn Iterator<Item = &&AudioClip>, over: &AudioClip| -> u64 {
            clips.map(|c| overlap_ticks(c, over)).sum()
        };
        // Part of a later take of the same phrase, like its lead-in.
        if muted_before || self.lanes.contains(clip.file_path.as_str()) {
            let near = |c: &&AudioClip| {
                clip.start_tick < c.end_tick().saturating_add(BEAT as u64)
                    && c.start_tick < clip.end_tick().saturating_add(BEAT as u64)
            };
            return self.version.iter().any(near);
        }
        if under(&mut self.version.iter(), clip) == 0 {
            return false;
        }
        // It took the place of the version's clips, or plays beside them.
        // All clips of one recording count together, however it was cut.
        let (mut then, mut still) = (0, 0);
        for part in self.now.iter().filter(|c| c.file_path == clip.file_path) {
            then += under(&mut self.version.iter(), part);
            still += under(&mut self.present.iter(), part);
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
fn runs(clips: &[AudioClip]) -> Vec<Vec<&AudioClip>> {
    let mut sorted: Vec<&AudioClip> = clips.iter().collect();
    sorted.sort_by_key(|c| c.start_tick);
    let mut runs: Vec<Vec<&AudioClip>> = Vec::new();
    let mut end = 0_u64;
    for clip in sorted {
        match runs.last_mut() {
            Some(run) if clip.start_tick < end.saturating_add(BEAT as u64) => run.push(clip),
            _ => runs.push(vec![clip]),
        }
        end = end.max(clip.end_tick());
    }
    runs
}

/// A version's clip offering every take the clips under it have now. It is
/// cut only where a shorter recording was added.
fn with_newer_takes(
    clip: &AudioClip,
    now: &[&AudioClip],
    tempo: &TempoMap,
    allocate: &mut impl FnMut() -> u64,
) -> Vec<AudioClip> {
    let under: Vec<&AudioClip> = now
        .iter()
        .copied()
        .filter(|c| overlaps(c, clip) && shares_recording(c, clip))
        .collect();
    let finder = TakeFinder::new(under.iter().copied().chain([clip]));
    // Whether `take`, cut to start at `at`, reaches the whole clip.
    let everywhere = |take: &AudioTake, at: u64| {
        let lead = tempo.tick_to_seconds(at) - tempo.tick_to_seconds(clip.start_tick);
        finder.find(&takes_at(clip, at, tempo), take).is_some()
            || take.offset_secs - lead > -5.0e-4
                && under
                    .iter()
                    .all(|c| finder.find(&takes_at(c, at, tempo), take).is_some())
    };
    let mut pieces = vec![clip.clone()];
    if !clip.looped && clip.warp_markers.is_empty() {
        for other in &under {
            let at = clip.start_tick.max(other.start_tick);
            if takes_at(other, at, tempo).iter().all(|t| everywhere(t, at)) {
                continue;
            }
            for cut in [other.start_tick, other.end_tick()] {
                if let Some(index) = pieces
                    .iter()
                    .position(|p| p.start_tick < cut && cut < p.end_tick())
                {
                    let cut_up = Project::split_audio_at(allocate, &pieces[index], cut, tempo);
                    pieces.splice(index..index + 1, cut_up);
                }
            }
        }
    }
    for piece in &mut pieces {
        let at = piece.start_tick;
        let mine = piece.stored_takes();
        let mut order: Vec<&AudioClip> = under
            .iter()
            .copied()
            .filter(|c| overlaps(c, piece))
            .collect();
        order.sort_by_key(|c| std::cmp::Reverse(overlap_ticks(c, piece)));
        let mut takes: Vec<AudioTake> = Vec::new();
        for other in order {
            let whole = other.start_tick <= at && piece.end_tick() <= other.end_tick();
            for take in takes_at(other, at, tempo) {
                if finder.find(&takes, &take).is_none() && (whole || everywhere(&take, at)) {
                    takes.push(take);
                }
            }
        }
        for take in &mine {
            match finder.find(&takes, take) {
                // The version's own slip wins over a later one.
                Some(index) => {
                    takes[index].offset_secs = take.offset_secs;
                    takes[index].name.clone_from(&take.name);
                }
                None => takes.push(take.clone()),
            }
        }
        let active = &mine[piece.active_take.min(mine.len() - 1)];
        piece.active_take = finder.find(&takes, active).unwrap_or(0);
        piece.takes = if takes.len() > 1 || !clip.takes.is_empty() {
            takes
        } else {
            Vec::new()
        };
        if piece.takes.is_empty() {
            piece.active_take = 0;
        }
    }
    pieces
}

#[cfg(test)]
mod tests;
